//! Authenticated, bounded duplex transport for resident Runtime clients.

use std::net::Shutdown;
use std::sync::atomic::AtomicBool;

use super::*;

pub(super) const REPLAY_LIMIT: usize = 32;
const HEARTBEAT: Duration = Duration::from_secs(2);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectParams {
    since_revision: Option<u64>,
}

pub(super) fn serve(
    mut stream: TcpStream,
    mut reader: BufReader<TcpStream>,
    request: ApiRequest,
    token: &str,
    sink: &EventSink,
    hub: &RuntimeHub,
) -> Result<(), IoError> {
    let params: ConnectParams = match parse_params(&request.params) {
        Ok(params) => params,
        Err(error) => return write_response(&mut stream, &ApiResponse::failure(request.id, error)),
    };
    stream.set_nodelay(true)?;
    stream.set_read_timeout(None)?;
    let (id, previous, replay, receiver) = subscribe(hub, params.since_revision);
    let result = (|| {
        write_response(
            &mut stream,
            &ApiResponse::success(
                request.id,
                json!({
                    "subscription_id": id,
                    "resumed": previous.is_some(),
                }),
            ),
        )?;
        let writer = Mutex::new(stream.try_clone()?);
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            std::thread::Builder::new().name("nebula-runtime-push".into()).spawn_scoped(
                scope,
                || {
                    let _ = push(&writer, previous, replay, receiver, &stop);
                    let _ = stream.shutdown(Shutdown::Both);
                },
            )?;
            let result = read_requests(&mut reader, &writer, token, sink, hub);
            stop.store(true, Ordering::Relaxed);
            hub.lock().subscribers.retain(|(subscription, _)| *subscription != id);
            let _ = stream.shutdown(Shutdown::Both);
            result
        })
    })();
    hub.lock().subscribers.retain(|(subscription, _)| *subscription != id);
    result
}

fn subscribe(
    hub: &RuntimeHub,
    since: Option<u64>,
) -> (u64, Option<RuntimeSnapshot>, Vec<RuntimeSnapshot>, Receiver<RuntimeSnapshot>) {
    let (sender, receiver) = mpsc::sync_channel(16);
    let mut state = hub.lock();
    state.next_subscription = state.next_subscription.saturating_add(1);
    let id = state.next_subscription;
    let index = since
        .and_then(|revision| state.recent_snapshots.iter().position(|s| s.revision == revision));
    let (previous, replay) = match index {
        Some(index) => (
            Some(state.recent_snapshots[index].clone()),
            state.recent_snapshots.iter().skip(index + 1).cloned().collect(),
        ),
        None => (None, state.current.iter().cloned().collect()),
    };
    state.subscribers.push((id, sender));
    (id, previous, replay, receiver)
}

fn frame(writer: &Mutex<TcpStream>, value: &impl Serialize) -> Result<(), IoError> {
    let mut stream = writer.lock().map_err(|_| IoError::other("runtime writer lock poisoned"))?;
    write_json_line(&mut *stream, value)
}

fn event(writer: &Mutex<TcpStream>, kind: &str, revision: u64, data: Value) -> Result<(), IoError> {
    frame(
        writer,
        &json!({ "protocol": PROTOCOL_NAME, "version": PROTOCOL_VERSION,
        "event": kind, "revision": revision, "data": data }),
    )
}

fn push(
    writer: &Mutex<TcpStream>,
    mut previous: Option<RuntimeSnapshot>,
    replay: Vec<RuntimeSnapshot>,
    receiver: Receiver<RuntimeSnapshot>,
    stop: &AtomicBool,
) -> Result<(), IoError> {
    for snapshot in replay {
        publish(writer, &mut previous, snapshot)?;
    }
    event(writer, "runtime.synced", previous.as_ref().map_or(0, |s| s.revision), Value::Null)?;
    let mut heartbeat_at = Instant::now() + HEARTBEAT;
    while !stop.load(Ordering::Relaxed) {
        if Instant::now() >= heartbeat_at {
            event(
                writer,
                "runtime.heartbeat",
                previous.as_ref().map_or(0, |s| s.revision),
                Value::Null,
            )?;
            heartbeat_at = Instant::now() + HEARTBEAT;
        }
        match receiver.recv_timeout(heartbeat_at.saturating_duration_since(Instant::now())) {
            Ok(snapshot) => publish(writer, &mut previous, snapshot)?,
            Err(RecvTimeoutError::Timeout) => {},
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

fn publish(
    writer: &Mutex<TcpStream>,
    previous: &mut Option<RuntimeSnapshot>,
    snapshot: RuntimeSnapshot,
) -> Result<(), IoError> {
    let revision = snapshot.revision;
    let prior = previous.as_ref();
    if prior.is_some_and(|s| s.revision >= revision) {
        return Ok(());
    }
    let exits_after = prior.and_then(|s| s.pane_lifecycles.last()).map_or(0, |e| e.sequence);
    for exit in snapshot
        .pane_lifecycles
        .iter()
        .filter(|e| e.sequence > exits_after && e.event == RuntimePaneLifecycleKind::Exited)
    {
        event(
            writer,
            "process_exited",
            revision,
            json!({
                "window_id": exit.window_id, "pane_id": exit.pane_id,
                "sequence": exit.sequence, "pid": exit.pid, "exit_code": exit.exit_code,
            }),
        )?;
    }
    let before: std::collections::HashMap<_, _> = prior
        .into_iter()
        .flat_map(|snapshot| &snapshot.windows)
        .flat_map(|window| {
            window
                .tabs
                .iter()
                .flat_map(move |tab| tab.panes.iter().map(move |pane| ((window.id, pane.id), pane)))
        })
        .collect();
    for window in &snapshot.windows {
        for pane in window.tabs.iter().flat_map(|tab| &tab.panes) {
            let old = before.get(&(window.id, pane.id));
            if old.is_none_or(|p| {
                p.state_change_seq != pane.state_change_seq || p.agent != pane.agent
            }) {
                event(
                    writer,
                    "pane_state_changed",
                    revision,
                    json!({
                        "window_id": window.id, "pane_id": pane.id, "task_state": pane.task_state,
                        "state_change_seq": pane.state_change_seq, "agent": pane.agent,
                    }),
                )?;
            }
        }
    }
    frame(writer, &ApiEvent::snapshot(snapshot.clone()))?;
    *previous = Some(snapshot);
    Ok(())
}

fn read_requests(
    reader: &mut BufReader<TcpStream>,
    writer: &Mutex<TcpStream>,
    token: &str,
    sink: &EventSink,
    hub: &RuntimeHub,
) -> Result<(), IoError> {
    let mut line = String::new();
    loop {
        line.clear();
        reader.take((MAX_REQUEST_BYTES + 1) as u64).read_line(&mut line)?;
        if line.is_empty() {
            return Ok(());
        }
        if line.len() > MAX_REQUEST_BYTES || !line.ends_with('\n') {
            return Err(IoError::new(
                std::io::ErrorKind::InvalidData,
                "invalid runtime frame length",
            ));
        }
        let response = match transport::decode_request(&line, token) {
            Ok(Some(request)) => respond(request, sink, hub),
            Ok(None) => return Ok(()),
            Err(response) => response,
        };
        frame(writer, &response)?;
    }
}

fn respond(request: ApiRequest, sink: &EventSink, hub: &RuntimeHub) -> ApiResponse {
    let result = match request.method.as_str() {
        "runtime.describe" => Ok(runtime_description()),
        "runtime.snapshot" => hub.current().map_or_else(
            || transport::dispatch_runtime_command(RuntimeCommand::Snapshot, sink, hub),
            |snapshot| Ok(json!(snapshot)),
        ),
        "runtime.connect" | "events.subscribe" | "pane.screen.subscribe" => {
            Err(ApiError::new("invalid_method", "this connection already carries runtime events"))
        },
        _ => RuntimeCommand::from_request(&request)
            .and_then(|command| transport::dispatch_runtime_command(command, sink, hub)),
    };
    match result {
        Ok(result) => ApiResponse::success(request.id, result),
        Err(error) => ApiResponse::failure(request.id, error),
    }
}

impl RuntimeHub {
    pub(crate) fn check_turn_target(
        &self,
        window_id: u64,
        pane_id: u64,
        expected: &command::TurnTarget,
    ) -> Result<(), ApiError> {
        let state = self.lock();
        let pane = state.current.as_ref().and_then(|s| s.pane(Some(window_id), pane_id).ok());
        if !pane.is_some_and(|pane| pane.state_change_seq == expected.state_change_seq) {
            return Err(ApiError::new(
                "stale_agent_session",
                "the pane state changed before submission",
            ));
        }
        Ok(())
    }
}

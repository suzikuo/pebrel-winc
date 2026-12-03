//! Per-pane screen subscriptions. The GUI only marks output dirty; a Runtime
//! connection projects and publishes it with bounded credit and an ordered baseline.
use super::*;
use std::collections::HashMap;
use std::sync::Condvar;

const FRAME_INTERVAL: Duration = Duration::from_millis(32);
const MEDIUM_RTT_INTERVAL: Duration = Duration::from_millis(96);
const HIGH_RTT_INTERVAL: Duration = Duration::from_millis(180);
const HEARTBEAT: Duration = Duration::from_secs(5);
const CREDIT: u64 = 16;

fn frame_interval(in_flight: u64) -> Duration {
    if in_flight <= 2 {
        FRAME_INTERVAL
    } else if in_flight <= 6 {
        MEDIUM_RTT_INTERVAL
    } else {
        HIGH_RTT_INTERVAL
    }
}

#[derive(Default)]
pub(super) struct ScreenStreams {
    next: AtomicU64,
    active: AtomicUsize,
    watchers: Mutex<HashMap<u64, Arc<Watcher>>>,
}

struct Watcher {
    target: PaneIdentity,
    state: Mutex<Progress>,
    ready: Condvar,
}

struct Progress {
    dirty_since: Option<Instant>,
    closed: bool,
    sent: u64,
    acknowledged: u64,
}

impl ScreenStreams {
    fn register(&self, target: PaneIdentity) -> (u64, Arc<Watcher>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let watch = Arc::new(Watcher {
            target,
            state: Mutex::new(Progress {
                dirty_since: Some(Instant::now()),
                closed: false,
                sent: 0,
                acknowledged: 0,
            }),
            ready: Condvar::new(),
        });
        let mut watchers = self.watchers.lock().unwrap();
        self.active.fetch_add(1, Ordering::Release);
        watchers.insert(id, watch.clone());
        (id, watch)
    }

    pub(super) fn changed(&self, target: PaneIdentity) {
        if self.active.load(Ordering::Acquire) == 0 {
            return;
        }
        for watch in self.watchers.lock().unwrap().values().filter(|watch| watch.target == target) {
            watch.state.lock().unwrap().dirty_since.get_or_insert_with(Instant::now);
            watch.ready.notify_one();
        }
    }

    fn control(&self, params: Control, unsubscribe: bool) -> Result<(), ApiError> {
        let watchers = self.watchers.lock().unwrap();
        let Some(watch) = watchers
            .get(&params.subscription_id)
            .filter(|watch| watch.target == (params.window_id, params.pane_id))
        else {
            return Err(ApiError::new("screen_stream_lost", "screen subscription is closed"));
        };
        let mut state = watch.state.lock().unwrap();
        if unsubscribe {
            state.closed = true;
        } else {
            let Some(sequence) = params.sequence.filter(|seq| *seq > 0 && *seq <= state.sent)
            else {
                return Err(ApiError::invalid_params("screen ack must name a sent frame"));
            };
            state.acknowledged = state.acknowledged.max(sequence);
        }
        watch.ready.notify_one();
        Ok(())
    }
}

struct Registration<'a>(&'a ScreenStreams, u64);

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        self.0.watchers.lock().unwrap().remove(&self.1);
        self.0.active.fetch_sub(1, Ordering::Release);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    window_id: u64,
    pane_id: u64,
    subscription_id: u64,
    sequence: Option<u64>,
}

pub(super) fn control_connection(
    stream: &mut TcpStream,
    request: ApiRequest,
    hub: &RuntimeHub,
) -> Result<(), IoError> {
    let unsubscribe = request.method == "pane.screen.unsubscribe";
    let response = match parse_params(&request.params)
        .and_then(|params| hub.screens.control(params, unsubscribe))
    {
        Ok(()) => ApiResponse::success(request.id, json!({})),
        Err(error) => ApiResponse::failure(request.id, error),
    };
    write_response(stream, &response)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Wake {
    Capture(Instant),
    Heartbeat,
    Closed,
}

impl Watcher {
    fn wait(&self, next_frame: Instant, heartbeat: Instant) -> Wake {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.closed {
                return Wake::Closed;
            }
            let now = Instant::now();
            let can_capture =
                state.dirty_since.is_some() && state.sent - state.acknowledged < CREDIT;
            if can_capture && now >= next_frame {
                return Wake::Capture(state.dirty_since.take().unwrap());
            }
            if now >= heartbeat {
                return Wake::Heartbeat;
            }
            let deadline = if can_capture { heartbeat.min(next_frame) } else { heartbeat };
            state = self.ready.wait_timeout(state, deadline - now).unwrap().0;
        }
    }
}

pub(super) fn subscribe_connection(
    stream: &mut TcpStream,
    mut request: ApiRequest,
    sink: &EventSink,
    hub: &RuntimeHub,
) -> Result<(), IoError> {
    let Some(params) = request.params.as_object_mut() else {
        let error = ApiError::invalid_params("screen subscription needs an object");
        return write_response(stream, &ApiResponse::failure(request.id, error));
    };
    params.entry("screen").or_insert_with(|| true.into());
    request.method = "pane.read".into();
    let (mut command, target) = match RuntimeCommand::from_request(&request) {
        Ok(
            command @ RuntimeCommand::ReadPane {
                window_id: Some(window),
                pane_id,
                screen: Some(_),
                ..
            },
        ) if window > 0 && pane_id > 0 => (command, (window, pane_id)),
        Err(error) => return write_response(stream, &ApiResponse::failure(request.id, error)),
        _ => {
            let error = ApiError::invalid_params(
                "screen subscription needs a screen and explicit window and pane IDs",
            );
            return write_response(stream, &ApiResponse::failure(request.id, error));
        },
    };
    let RuntimeCommand::ReadPane { lines, .. } = &mut command else { unreachable!() };
    *lines = 0; // The full grid is the stream's output. Text tails are served by pane.read.
    let (id, watch) = hub.screens.register(target);
    let _registration = Registration(&hub.screens, id);
    stream.set_nodelay(true)?;
    write_response(stream, &ApiResponse::success(request.id, json!({"subscription_id": id})))?;
    let mut baseline = mobile_screen::ScreenBaseline::default();
    let mut screen_seq = 0;
    let mut next_frame = Instant::now();
    let mut heartbeat = next_frame + HEARTBEAT;
    loop {
        match watch.wait(next_frame, heartbeat) {
            Wake::Closed => return Ok(()),
            Wake::Heartbeat => {
                write_json_line(
                    stream,
                    &json!({
                        "protocol":PROTOCOL_NAME,"version":PROTOCOL_VERSION,
                        "event":"pane.screen.heartbeat","subscription_id":id
                    }),
                )?;
                heartbeat = Instant::now() + HEARTBEAT;
            },
            Wake::Capture(dirty_since) => {
                let in_flight = {
                    let state = watch.state.lock().unwrap();
                    state.sent.saturating_sub(state.acknowledged)
                };
                next_frame = Instant::now() + frame_interval(in_flight);
                let mut data = match dispatch_runtime_command(command.clone(), sink, hub) {
                    Ok(data) => data,
                    Err(error) => {
                        return write_json_line(
                            stream,
                            &json!({
                                "protocol":PROTOCOL_NAME,"version":PROTOCOL_VERSION,
                                "event":"pane.screen.error","subscription_id":id,"error":error
                            }),
                        );
                    },
                };
                if let RuntimeCommand::ReadPane {
                    screen: Some(ScreenMode::History { start: None, rows }),
                    ..
                } = &mut command
                    && let Some(live) = data["screen"]["history"]["live_rows"].as_u64()
                {
                    *rows = (live as usize + 16).min(200);
                }
                baseline.encode(&mut data, screen_seq);
                let next = data["screen_seq"].as_u64().unwrap_or_default();
                if next != 0 && next == screen_seq {
                    continue;
                }
                screen_seq = next;
                if let Some(object) = data.as_object_mut() {
                    object.remove("text");
                }
                let sequence = {
                    let mut state = watch.state.lock().unwrap();
                    if state.closed {
                        return Ok(());
                    }
                    state.sent += 1;
                    state.sent
                };
                data["desktop_ms"] = json!(dirty_since.elapsed().as_secs_f64() * 1000.0);
                write_json_line(
                    stream,
                    &json!({
                        "protocol":PROTOCOL_NAME,"version":PROTOCOL_VERSION,
                        "event":"pane.screen.frame","subscription_id":id,"sequence":sequence,"data":data
                    }),
                )?;
                heartbeat = Instant::now() + HEARTBEAT;
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_screen_stream_is_pane_scoped_and_keeps_dirty_output_at_the_credit_limit() {
        let streams = ScreenStreams::default();
        let (id, watch) = streams.register((1, 2));
        let _registration = Registration(&streams, id);
        let now = Instant::now();
        assert!(matches!(watch.wait(now, now), Wake::Capture(_)));
        streams.changed((2, 2));
        assert_eq!(watch.wait(now, now), Wake::Heartbeat);
        watch.state.lock().unwrap().sent = CREDIT;
        streams.changed((1, 2));
        streams.changed((1, 2));
        assert_eq!(watch.wait(now, now), Wake::Heartbeat);
        let control =
            |window_id, sequence| Control { window_id, pane_id: 2, subscription_id: id, sequence };
        assert!(streams.control(control(2, Some(1)), false).is_err());
        assert!(streams.control(control(1, Some(CREDIT + 1)), false).is_err());
        streams.control(control(1, Some(1)), false).unwrap();
        assert!(matches!(watch.wait(now, now), Wake::Capture(_)));
        assert_eq!(watch.wait(now, now), Wake::Heartbeat);
        streams.control(control(1, None), true).unwrap();
        assert_eq!(watch.wait(now, now), Wake::Closed);
    }

    #[test]
    fn mobile_screen_stream_pushes_a_desktop_change_over_the_wire_without_another_request() {
        let hub = RuntimeHub::new();
        let output = Arc::new(Mutex::new("a"));
        let sink = EventSink::Callback(Arc::new({
            let output = output.clone();
            move |callback| {
                let RuntimeCallback::Control(dispatch) = callback else { panic!() };
                assert!(matches!(
                    dispatch.command,
                    RuntimeCommand::ReadPane { window_id: Some(1), pane_id: 2, lines: 0, .. }
                ));
                let glyph = *output.lock().unwrap();
                let mut rows = vec![vec![json!([" ", 1, -257, -258, 0]); 100]; 26];
                rows[25][0][0] = json!(glyph);
                dispatch.respond(Ok(json!({"window_id":1,"pane_id":2,"text":glyph,"screen":{
                    "version":1,"columns":100,"rows":rows,"cursor":[1,25,1],"palette":[],
                    "history":{"first":0,"oldest":0,"end":26,"live_start":0,"live_rows":26,"application_scroll":false}
                }})));
            }
        }));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let token = "11111111111111111111111111111111";
        let mut client = TcpStream::connect(address).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let request = ApiRequest::new(
            token.into(),
            "pane.screen.subscribe",
            json!({
                "window_id":1,"pane_id":2,"screen":true,"screen_history":{"rows":200}
            }),
        );
        write_json_line(&mut client, &request).unwrap();
        let (server, _) = listener.accept().unwrap();
        let worker = std::thread::spawn({
            let hub = hub.clone();
            let sink = sink.clone();
            move || handle_connection(server, token, &sink, &hub).unwrap()
        });
        let mut reader = BufReader::new(client);
        let mut read = || {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        let id = read()["result"]["subscription_id"].as_u64().unwrap();
        let initial = read();
        assert_eq!(initial["sequence"], 1);
        assert_eq!(initial["data"]["screen"]["rows"][25][0][0], "a");
        *output.lock().unwrap() = "b";
        hub.record_screen_changed(1, 2);
        let changed = read();
        assert_eq!(changed["sequence"], 2);
        assert!(changed["data"]["desktop_ms"].as_f64().is_some_and(|ms| ms >= 0.0));
        assert!(changed["data"].get("text").is_none());
        assert_eq!(changed["data"]["screen_delta"]["rows"].as_array().unwrap().len(), 1);
        assert_eq!(changed["data"]["screen_delta"]["rows"][0][1][0][0], "b");
        hub.screens
            .control(
                Control { window_id: 1, pane_id: 2, subscription_id: id, sequence: None },
                true,
            )
            .unwrap();
        worker.join().unwrap();
        assert_eq!(hub.screens.active.load(Ordering::Acquire), 0);
    }
}

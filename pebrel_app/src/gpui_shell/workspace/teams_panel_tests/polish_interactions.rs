use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

struct HubFixture(TcpListener);

struct Request {
    socket: TcpStream,
    body: Vec<u8>,
}

impl HubFixture {
    fn new() -> Self {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        Self(socket)
    }

    fn endpoint(&self) -> HubEndpoint {
        HubEndpoint { url: format!("http://{}", self.0.local_addr().unwrap()) }
    }

    fn expect(&self, window: &mut VisualTestContext, route: &str) -> Request {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut socket = loop {
            window.executor().advance_clock(Duration::from_millis(1));
            draw(window);
            match self.0.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "missing request {route}");
                    std::thread::sleep(Duration::from_millis(5));
                },
                Err(error) => panic!("accepting {route}: {error}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), format!("{route} HTTP/1.1"));
        let mut length = 0;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line.trim().is_empty() {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        Request { socket, body }
    }

    fn assert_idle(&self) {
        assert_eq!(self.0.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }
}

impl Request {
    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    fn reply(self, status: &str, body: serde_json::Value) {
        self.send(status, body);
    }

    fn send(mut self, status: &str, body: serde_json::Value) -> TcpStream {
        let body = body.to_string();
        write!(self.socket, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        self.socket
    }

    fn reply_late(self, body: serde_json::Value, window: &mut VisualTestContext) {
        let mut socket = self.send("200 OK", body);
        assert_eq!(socket.read(&mut [0; 1]).unwrap(), 0, "client read the reply and closed");
        window.executor().advance_clock(Duration::from_millis(1));
        draw(window);
    }
}

fn wait_for(window: &mut VisualTestContext, selector: &'static str, visible: bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        window.executor().advance_clock(Duration::from_millis(1));
        draw(window);
        if window.debug_bounds(selector).is_some() == visible {
            return;
        }
        assert!(Instant::now() < deadline, "expected {selector} visibility to be {visible}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

const PENDING: &str = "GET /api/projects/proj/messages/pending?member_id=m1";

fn pending_page(id: &str, batch: u64, cursor: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "member_id": "m1",
        "batch_version": batch,
        "held_total": 3,
        "messages": [{
            "id": id, "from_id": "pm", "thread_id": "general", "thread_title": "全员群",
            "summary": id, "body": id, "status": "held", "held": true,
        }],
        "page": {"next_cursor": cursor},
        "obligations": [],
        "current_turn": null,
    })
}

fn open_first_pending(
    panel: &Entity<TeamsPanel>,
    window: &mut VisualTestContext,
    hub: &HubFixture,
) {
    panel.update(window, |panel, cx| {
        panel.endpoint = Some(hub.endpoint());
        panel.data.pending_held = crate::teams::HeldSummary {
            total: 3,
            members: vec![crate::teams::HeldMember {
                member_id: "m1".into(),
                held_total: 3,
                batch_version: 1,
            }],
        };
        cx.notify();
    });
    draw(window);
    click_control(window, "teams-held-entry");
    draw(window);
    hub.assert_idle();
    click_control(window, "teams-held-member-m1");
}

#[gpui::test]
fn pending_controls_reload_the_first_page_on_batch_changes_and_conflicts(cx: &mut TestAppContext) {
    let hub = HubFixture::new();
    let (panel, window) = open_conversation(cx);
    open_first_pending(&panel, window, &hub);
    let first = hub.expect(window, PENDING);
    assert!(first.body.is_empty());
    assert!(window.debug_bounds("teams-pending-loading").is_some());
    first.reply("503 Service Unavailable", serde_json::json!({"error":"fixture unavailable"}));
    wait_for(window, "teams-pending-error", true);
    assert!(window.debug_bounds("teams-pending-skip-batch").is_none());

    click_control(window, "teams-pending-refresh");
    hub.expect(window, PENDING).reply("200 OK", pending_page("first", 1, Some("old")));
    wait_for(window, "teams-pending-item-first", true);
    click_control(window, "teams-pending-more");
    hub.expect(window, &format!("{PENDING}&cursor=old"))
        .reply("200 OK", pending_page("stale-tail", 2, None));

    let replacement = hub.expect(window, PENDING);
    assert!(window.debug_bounds("teams-pending-item-stale-tail").is_none());
    assert!(window.debug_bounds("teams-pending-item-first").is_none());
    assert!(window.debug_bounds("teams-pending-skip-batch").is_none());
    assert!(window.debug_bounds("teams-pending-loading").is_some());
    replacement.reply("200 OK", pending_page("new-head", 2, None));
    wait_for(window, "teams-pending-item-new-head", true);

    click_control(window, "teams-pending-skip-batch");
    wait_for(window, "teams-pending-confirm", true);
    click_control(window, "teams-pending-confirm");
    let resolve = hub.expect(window, "POST /api/projects/proj/messages/pending/resolve");
    assert_eq!(
        resolve.json(),
        serde_json::json!({
            "member_id":"m1", "action":"skip", "batch_version":2,
        })
    );
    resolve.reply(
        "409 Conflict",
        serde_json::json!({"error":"stale_batch_version","current_batch_version":3}),
    );
    let replacement = hub.expect(window, PENDING);
    assert!(window.debug_bounds("teams-pending-skip-batch").is_none());
    replacement.reply("200 OK", pending_page("latest-head", 3, None));
    wait_for(window, "teams-pending-item-latest-head", true);
    assert!(window.debug_bounds("teams-pending-item-new-head").is_none());
    hub.assert_idle();
}

#[gpui::test]
fn pending_discards_late_responses_after_back_and_team_switch(cx: &mut TestAppContext) {
    let hub = HubFixture::new();
    let (panel, window) = open_conversation(cx);
    open_first_pending(&panel, window, &hub);
    let left = hub.expect(window, PENDING);
    click_control(window, "teams-detail-back");
    draw(window);
    click_control(window, "teams-member-pending");
    let reopened = hub.expect(window, PENDING);
    reopened.reply("200 OK", pending_page("reopened", 2, None));
    wait_for(window, "teams-pending-item-reopened", true);
    left.reply_late(pending_page("old-page", 1, None), window);
    assert!(window.debug_bounds("teams-pending-item-old-page").is_none());
    assert!(window.debug_bounds("teams-pending-item-reopened").is_some());

    click_control(window, "teams-pending-refresh");
    let switched = hub.expect(window, PENDING);
    panel.update_in(window, |panel, window, cx| {
        let mut next = chat_with_details();
        next.project.as_mut().unwrap().id = "other".into();
        panel.apply(
            TeamsFetchResult {
                endpoint: Some(hub.endpoint()),
                online: true,
                snapshot: Ok(next),
                matches: vec![],
            },
            cx,
        );
        panel.in_conversation = true;
        panel.open_chat_detail(ChatDetailView::Member("m1".into()), window, cx);
        cx.notify();
    });
    draw(window);
    click_control(window, "teams-member-pending");
    let other = hub.expect(window, "GET /api/projects/other/messages/pending?member_id=m1");
    other.reply("200 OK", pending_page("other-project", 4, None));
    wait_for(window, "teams-pending-item-other-project", true);
    switched.reply_late(pending_page("old-team", 3, None), window);
    for stale in [
        "teams-pending-item-old-team",
        "teams-pending-item-old-page",
        "teams-pending-item-reopened",
    ] {
        assert!(window.debug_bounds(stale).is_none());
    }
    assert!(window.debug_bounds("teams-pending-item-other-project").is_some());
    panel.read_with(window, |panel, _| {
        assert_eq!(panel.data.pending_held.members[0].batch_version, 4);
    });
}

#[gpui::test]
fn clear_confirmation_posts_the_captured_tail_and_keeps_new_messages(cx: &mut TestAppContext) {
    let hub = HubFixture::new();
    let (panel, window) = open_conversation(cx);
    panel.update(window, |panel, cx| {
        panel.endpoint = Some(hub.endpoint());
        panel.window_active = false;
        panel.data.recent_messages[0].seq = 41;
        cx.notify();
    });
    draw(window);
    click_control(window, "teams-chat-channel-title");
    wait_for(window, "teams-general-clear", true);
    click_control(window, "teams-general-clear");
    let tail = hub.expect(window, "GET /api/projects/proj/threads/general/messages");
    tail.reply(
        "200 OK",
        serde_json::json!({"messages":[{"id":"old","seq":41,"thread_id":"general"}]}),
    );
    wait_for(window, "teams-general-clear-confirm", true);

    let mut current = chat_with_details();
    current.active_thread_id = Some("general".into());
    current.thread_messages = [(41, "old"), (42, "new")]
        .map(|(seq, id)| TeamMessage {
            id: id.into(),
            seq,
            from_id: "pm".into(),
            to_id: "human".into(),
            kind: "chat".into(),
            thread_id: "general".into(),
            body: id.into(),
            ..Default::default()
        })
        .to_vec();
    let mut after_clear = current.clone();
    after_clear.thread_messages.remove(0);
    after_clear.recent_messages.clear();
    after_clear.threads[0].cleared_rowid = 41;
    after_clear.threads[0].unread_count = 1;
    after_clear.threads[0].last_message_preview = Some("new".into());
    panel.update(window, |panel, cx| {
        panel.data = current;
        panel.fetch = snapshot_fetch(after_clear);
        panel.sync_chat_feed(cx);
        cx.notify();
    });
    draw(window);
    click_control(window, "teams-general-clear-confirm");
    let clear = hub.expect(window, "POST /api/projects/proj/threads/general/clear");
    assert_eq!(clear.json(), serde_json::json!({"tail_rowid":41}));
    clear.reply(
        "200 OK",
        serde_json::json!({
            "thread_id":"general", "cleared_rowid":41, "read_cursor_rowid":41, "unread_count":1,
        }),
    );
    wait_for(window, "teams-general-clear-confirm", false);
    wait_for(window, "teams-message-new", true);
    assert!(window.debug_bounds("teams-message-old").is_none());
    panel.read_with(window, |panel, _| {
        assert_eq!(
            panel.messages("general").map(|message| message.seq).collect::<Vec<_>>(),
            vec![42]
        );
        assert_eq!(panel.data.threads[0].unread_count, 1);
    });
}

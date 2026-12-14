//! Deliver background task results to the originating legacy window.

use std::io;

use winit::event_loop::EventLoopProxy;
use winit::window::WindowId;

use super::{Event, EventType};
use crate::ai_assistant::{self, AssistantConfig, FixRequest};
use crate::ai_providers::{self, ProviderTestRequest};
use crate::runtime_api::{RuntimeCommand, RuntimeDispatch};
use crate::ssh_session::{self, SshTestRequest};

pub(super) fn spawn_proxy_test(
    request_id: u64,
    proxy: EventLoopProxy<Event>,
    window_id: WindowId,
) -> io::Result<()> {
    ssh_session::runtime()?.spawn(async move {
        let result = ssh_session::run_proxy_test(request_id).await;
        let _ = proxy.send_event(Event::new(
            EventType::ProxyTestDone {
                request_id: result.request_id,
                outcome: result.outcome,
                elapsed_ms: result.elapsed_ms,
            },
            window_id,
        ));
    });
    Ok(())
}

pub(super) fn spawn_ssh_test(
    request: SshTestRequest,
    proxy: EventLoopProxy<Event>,
    window_id: WindowId,
) -> io::Result<()> {
    ssh_session::runtime()?.spawn(async move {
        let result = ssh_session::run_test(request).await;
        let _ = proxy.send_event(Event::new(
            EventType::SshTestDone {
                request_id: result.request_id,
                destination: result.destination,
                ok: result.ok,
                message: result.message,
                elapsed_ms: result.elapsed_ms,
            },
            window_id,
        ));
    });
    Ok(())
}

pub(super) fn spawn_provider_test(
    request: ProviderTestRequest,
    proxy: EventLoopProxy<Event>,
    window_id: WindowId,
) -> io::Result<()> {
    std::thread::Builder::new()
        .name("pebrel-provider-test".into())
        .spawn(move || {
            let result = ai_providers::test_provider(&request.provider);
            let _ = proxy.send_event(Event::new(
                EventType::ProviderTestDone {
                    request_id: request.request_id,
                    provider_id: result.provider_id,
                    outcome: result.outcome,
                    elapsed_ms: result.elapsed_ms,
                },
                window_id,
            ));
        })
        .map(|_| ())
}

pub(super) fn spawn_fix_request(
    proxy: EventLoopProxy<Event>,
    cfg: AssistantConfig,
    req: FixRequest,
) {
    let spawned = std::thread::Builder::new().name("nebula-ai-fix".into()).spawn(move || {
        let fix = ai_assistant::request_fix(&cfg, &req);
        let _ = proxy.send_event(Event::new(
            EventType::AiFixReady { pane: req.pane, seq: req.seq, fix },
            None,
        ));
    });
    if let Err(err) = spawned {
        log::warn!("assistant: spawn failed: {err}");
    }
}

/// Paste the remote clipboard upload path without submitting it.
pub(super) fn dispatch_prompt(proxy: &EventLoopProxy<Event>, pane_id: u64, text: String) {
    let (dispatch, _receiver) = RuntimeDispatch::new(RuntimeCommand::Prompt {
        window_id: None,
        pane_id,
        text,
        submit: false,
        expected: None,
    });
    if proxy.send_event(Event::new(EventType::RuntimeControl(dispatch), None)).is_err() {
        log::warn!("prompt dispatch failed: event loop is gone");
    }
}

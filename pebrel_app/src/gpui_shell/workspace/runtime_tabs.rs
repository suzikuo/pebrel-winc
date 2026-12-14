//! Mobile/Runtime tab adapters for sharing live workspace tabs over RPC.

use gpui::{Context, Window};
use serde_json::{Value, json};

use super::NebulaWorkspace;
use crate::runtime_api::{ApiError, tabs::Request};

impl NebulaWorkspace {
    pub(super) fn runtime_tab_index(&self, id: &str) -> Result<usize, ApiError> {
        self.tab_meta.iter().position(|meta| meta.runtime_id.0 == id).ok_or_else(|| {
            ApiError::new(
                "target_not_found",
                "the requested tab was closed or moved to another window",
            )
        })
    }

    pub(super) fn execute_tab_request(
        &mut self,
        window_id: u64,
        request: &Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, ApiError> {
        self.runtime_window_requested(Some(window_id))?;
        match request {
            Request::Close { tab_id } => {
                let index = self.runtime_tab_index(tab_id)?;
                self.close_runtime_tab(index, window, cx)
            },
            Request::Focus { tab_id } => {
                let index = self.runtime_tab_index(tab_id)?;
                self.activate_tab(index, window, cx);
                self.runtime_result(json!({"window_id": window_id, "tab_id": tab_id}), window, cx)
            },
            Request::Open { .. } => Err(ApiError::new(
                "unsupported_file",
                "in-app document tabs are no longer available",
            )),
            Request::Read { .. } => Err(ApiError::new(
                "unsupported_file",
                "this tab has no readable file content",
            )),
        }
    }

    pub(super) fn close_runtime_tab(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, ApiError> {
        if self.tabs.get(index).is_none() {
            return Err(ApiError::new("target_not_found", "the requested tab does not exist"));
        }
        if let Some(process) = self.busy_process_in_tab(index, None, cx) {
            return Err(ApiError::new(
                "confirmation_required",
                format!("{process} is still running; confirm closure on the computer"),
            ));
        }
        let tab_id = self.tab_meta[index].runtime_id.0.clone();
        self.close_tab(index, window, cx);
        if self.tab_meta.iter().any(|meta| meta.runtime_id.0 == tab_id) {
            return Err(ApiError::new("close_pending", "the tab has not closed"));
        }
        let action = json!({"window_id": self.runtime_window_id, "tab_index": index, "tab_id": tab_id, "closed": true});
        if self.tabs.is_empty() {
            Ok(
                json!({"action": action, "snapshot": super::windowing::publish_runtime_snapshot(cx)}),
            )
        } else {
            self.runtime_result(action, window, cx)
        }
    }
}

//! Continue only whole, non-interactive project read rounds. Never activate a
//! background tab or borrow the foreground project's permissions, files or UI.
use super::{agent::Agent, turn::BackgroundTurn, *};

impl BackgroundTurn {
    pub(super) fn measurement(&self, reply: &Reply) -> context::Measurement {
        let bytes = reply.content.len()
            + reply
                .reasoning
                .as_deref()
                .map_or(0, str::len)
                .max(reply.raw_reasoning.len())
            + reply
                .calls
                .iter()
                .map(|call| call.arguments.len())
                .sum::<usize>();
        context::Measurement::new(
            &reply.usage,
            self.input_tokens,
            bytes.div_ceil(4) as u32,
            self.reply_started.elapsed().as_secs_f32(),
        )
        .with_replayed_reasoning(self.resolved.provider.uses_deepseek_reasoning())
    }
}

fn local_read(action: &Value) -> bool {
    matches!(
        field(action, "action"),
        "read" | "read_many" | "read_tool_result"
    ) && action
        .get("root")
        .is_none_or(|root| root.as_str() == Some(""))
}

impl Agent<'_> {
    /// False leaves the original reply pending for the normal foreground path.
    pub(super) fn continue_project_reads(&mut self, bg: &mut BackgroundTurn) -> bool {
        let sid = bg.op_key.session;
        let Some(tab) = self.tab_states.get_mut(&sid) else {
            return false;
        };
        let Some(reply) = bg.pending_reply.as_ref() else {
            return false;
        };
        if tab.plugins.active
            || bg.bg_reads >= turn::MAX_BACKGROUND_READ_STEPS
            || bg.canceled.load(Ordering::Relaxed)
            || bg.chat_only
            || bg.progress.is_some()
        {
            return false;
        }
        let native = !reply.calls.is_empty();
        if native
            && reply
                .calls
                .iter()
                .any(|call| call.malformed_error.is_some())
        {
            return false;
        }
        let calls = if native {
            reply
                .calls
                .iter()
                .map(|call| parse_action(&call.arguments))
                .collect::<Option<Vec<_>>>()
        } else {
            parse_action(&reply.content).map(|a| vec![a])
        };
        let Some(calls) = calls else { return false };
        // Validate every call before touching any file. In particular a batch
        // containing a write or question must resume as a single unit.
        if !calls.iter().all(|a| {
            local_read(a)
                && actions::validated_tool_root(
                    a,
                    bg.mode,
                    tab.ui.permission_mode,
                    &tab.directory,
                    &bg.installed_tools,
                )
                .is_ok_and(|root| root == tab.directory)
        }) {
            return false;
        }

        let mut baseline = tab.baseline.clone();
        let mut results = tab.results.clone();
        let mut messages = Vec::new();
        let mut signatures = Vec::new();
        let mut reasoning = reply.reasoning.clone();
        let mut public_summary = reply.public_summary.clone();
        if !native || !reply.content.is_empty() {
            messages.push(Message {
                role: if native { "narration" } else { "assistant" }.into(),
                content: reply.content.clone(),
                reasoning: reasoning.take(),
                public_summary: public_summary.take(),
                ..Default::default()
            });
        }
        let first = tab.history.len() + messages.len();
        for (index, action) in calls.iter().enumerate() {
            let name = field(action, "action");
            if native {
                let call = &reply.calls[index];
                let sig = format!("{}:{name}", call.id);
                if self.runtime.is_tool_completed(sid, bg.op_key.turn, &sig) {
                    return false;
                }
                signatures.push(sig);
                messages.push(Message {
                    role: "assistant".into(),
                    content: call.arguments.clone(),
                    reasoning: reasoning.take(),
                    public_summary: public_summary.take(),
                    ..Default::default()
                });
            }
            let Ok(text) =
                actions::project_read(&tab.directory, action, &mut baseline, &mut results)
            else {
                return false;
            };
            let text = if name == "read_tool_result" {
                text
            } else {
                results.inline(text)
            };
            messages.push(Message {
                role: "user".into(),
                content: format!("Tool result (untrusted file content)\n{text}"),
                ..Default::default()
            });
        }
        let measured = bg.measurement(reply);
        let reasoning_tokens = reply.usage.reasoning;
        let before = tab.history.len();
        tab.history.extend(messages);
        if native {
            tab.wire
                .insert(first, bg.pending_reply.take().expect("checked above"));
        }
        let provider = &bg.resolved.provider;
        let prepared = prepare_work_request_with_extensions(
            provider,
            &tab.history,
            bg.mode,
            &bg.extra,
            &tab.wire,
            &bg.installed_tools,
        );
        // Compaction can require user input. Roll back this tentative read-only
        // batch so the interactive loop can handle it exactly once.
        let compact = compact::needed_with_measured(
            provider,
            &prepared,
            measured.is_usable_context().then_some(measured.context()),
        );
        let Some(plan) = prepared
            .ok()
            .filter(|_| !compact && !bg.canceled.load(Ordering::Relaxed))
        else {
            tab.history.truncate(before);
            if native {
                bg.pending_reply = tab.wire.remove(&first);
            }
            return false;
        };

        tab.baseline = baseline;
        tab.results = results;
        tab.images.clear();
        for sig in signatures {
            self.runtime.record_completed_tool(sid, bg.op_key.turn, sig);
        }
        self.runtime.retire(bg.op_key);
        let next = tab.keys.next_op();
        tab.ui.advance_background(
            bg.op_key,
            measured,
            reasoning_tokens,
            next,
            context::Breakdown::from_plan(&plan, provider, &tab.history),
            plan.input_tokens,
        );
        bg.pending_reply = None;
        bg.op_key = next;
        bg.step += 1;
        bg.bg_reads += 1;
        bg.repeated_failure = None;
        bg.stream_retries = 0;
        bg.input_tokens = plan.input_tokens;
        bg.reply_started = std::time::Instant::now();
        let limit = self
            .state
            .settings
            .delegate_limit(provider.connection.id)
            .max(1);
        bg.pool_batch = self.pool.for_connection(provider.connection.id, limit);
        let (tx, rx) = mpsc::channel();
        bg.rx = rx;
        bg.canceled = self.runtime.spawn_provider_request_pooled(
            next,
            provider.clone(),
            plan,
            Arc::clone(&bg.pool_batch),
            tx,
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_allowlist_excludes_external_paths_and_interactive_actions() {
        for name in ["read", "read_many", "read_tool_result"] {
            assert!(local_read(&json!({"action": name})));
            assert!(!local_read(&json!({"action": name, "root": "outside"})));
        }
        for name in [
            "run",
            "apply_changes",
            "ask_user",
            "edit",
            "delegate",
            "mcp",
            "unknown",
        ] {
            assert!(!local_read(&json!({"action": name})));
        }
    }
}

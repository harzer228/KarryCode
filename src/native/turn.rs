use super::actions::ToolRound;
use super::agent::{Agent, recovery_allows};
use super::commands::{
    LiveSessionOutcome, choose_reasoning, edit_agent_settings, edit_available_reasoning,
    live_reasoning, search_menu, show_web_search,
};
use super::*;

pub(super) const MAX_BACKGROUND_READ_STEPS: usize = 64;
pub(super) const MAX_CONSECUTIVE_SAME_FAILURES: u8 = 6;
const MAX_STREAM_RETRIES: usize = 3;
const STREAM_RETRY_DELAYS_MS: [u64; MAX_STREAM_RETRIES] = [1000, 2500, 5000];

fn can_retry_interrupted_stream(interrupted: bool, stream_retries: usize, output: &str) -> bool {
    interrupted && stream_retries < MAX_STREAM_RETRIES && output.trim().is_empty()
}

pub(super) fn save_partial_reply(history: &mut Vec<Message>, output: String) {
    let partial = output.trim_start();
    if partial.is_empty() || partial.starts_with('{') || partial.starts_with("```json") {
        return;
    }
    history.push(Message {
        role: "interrupted".into(),
        content: output,
        ..Default::default()
    });
}

pub(super) struct BackgroundTurn {
    pub op_key: events::OpKey,
    pub canceled: Arc<AtomicBool>,
    pub rx: mpsc::Receiver<runtime::Envelope>,
    pub resolved: effort::Resolved,
    pub turn_mode: DialogMode,
    pub input_tokens: u32,
    pub reply_started: std::time::Instant,
    pub pool_batch: Arc<subagents::Batch>,
    pub chat_only: bool,
    pub draft_plan: work_plan::WorkPlan,
    pub settings_changed: bool,
    pub label: String,
    pub step: usize,
    pub bg_reads: usize,
    pub stream_retries: usize,
    pub repeated_failure: Option<(String, String, u8)>,
    pub pending_reply: Option<Reply>,
    pub progress: Option<actions::RoundProgress>,
    // Snapshot the owning project's prompt and tools when focus moves away.
    pub mode: RequestMode,
    pub extra: String,
    pub installed_tools: Vec<extensions::Tool>,
}

pub(super) enum TurnOutcome {
    Finished {
        settings_changed: bool,
        succeeded: bool,
    },
    Parked(tabs::TabCommand),
    ParkedOpenSession(usize),
    ParkedCommand(String),
    ParkedFork {
        index: usize,
    },
    DeleteActiveSession {
        session_index: usize,
        settings_changed: bool,
    },
    MessageAction {
        index: usize,
        action: ui::MessageAction,
        settings_changed: bool,
    },
}

impl Agent<'_> {
    pub(super) fn run_turn(
        &mut self,
        turn_resolved: &effort::Resolved,
        turn_mode: DialogMode,
        label: &str,
        greeting: bool,
    ) -> Result<TurnOutcome> {
        self.run_turn_inner(turn_resolved, turn_mode, label, greeting, None)
    }

    pub(super) fn resume_background_turn(&mut self, bg: BackgroundTurn) -> Result<TurnOutcome> {
        let resolved = bg.resolved.clone();
        let turn_mode = bg.turn_mode;
        let label = bg.label.clone();
        let greeting = bg.mode.greeting;
        self.run_turn_inner(&resolved, turn_mode, &label, greeting, Some(bg))
    }

    fn record_pool_limit(&mut self, connection: u32, batch: &subagents::Batch) -> bool {
        if let Some(learned) = batch.learned() {
            let limits = &mut self.state.settings.provider_limits;
            if limits.get(&connection).is_none_or(|current| {
                learned.count < current.count
                    || (learned.count == current.count && current.estimated && !learned.estimated)
            }) {
                limits.insert(connection, learned);
                self.screen.notice(&trf!(
                    "Предел параллельных запросов подключения · {}{}",
                    "Concurrent request limit for connection · {}{}",
                    learned.count,
                    if learned.estimated {
                        tr!(" (оценка)", " (estimate)")
                    } else {
                        ""
                    },
                ));
                return true;
            }
        }
        false
    }

    fn run_turn_inner(
        &mut self,
        turn_resolved: &effort::Resolved,
        turn_mode: DialogMode,
        label: &str,
        greeting: bool,
        mut resumed: Option<BackgroundTurn>,
    ) -> Result<TurnOutcome> {
        let turn_provider = &turn_resolved.provider;
        let directory_copy = self.directory.clone();
        let directory = directory_copy.as_path();
        let preferences = self.preferences();
        let mut draft = resumed
            .as_ref()
            .map_or_else(|| self.plan.clone(), |bg| bg.draft_plan.clone());
        let mut settings_changed = resumed.as_ref().is_some_and(|bg| bg.settings_changed);
        let mut repeated_failure: Option<(String, String, u8)> =
            resumed.as_mut().and_then(|bg| bg.repeated_failure.take());
        let mut mode = self
            .state
            .request_mode(turn_provider, self.diagnose, self.planning);
        mode.greeting = greeting;
        mode.headless = self.screen.is_headless();
        mode.creator = self.authoring && !self.diagnose && !self.planning;
        mode.browser = self.browser_enabled;
        mode.mcp = !self.hub.tools().is_empty();
        let mut step = resumed.as_ref().map_or(0, |bg| bg.step);
        let mut stream_retries = resumed.as_ref().map_or(0, |bg| bg.stream_retries);
        let mut compacted_step = None;
        let mut succeeded = false;
        self.plugins.active = !turn_provider.chat_only
            && !mode.greeting
            && !mode.headless
            && !mode.worker
            && !mode.diagnose
            && !mode.planning
            && !self.recovery
            && !self.state.settings.plugins.is_empty();
        let server_tools = if self.plugins.active {
            let init = self
                .plugins
                .prepare(
                    self.root,
                    directory,
                    &self.state.settings.plugins,
                    self.session_id,
                    &mut self.screen,
                )
                .and_then(|tools| {
                    if resumed.is_none()
                        && let Some(prompt) = self.history.last()
                        && prompt.role == "user"
                        && !prompt.content.starts_with("Tool result")
                    {
                        self.plugins
                            .hook("prompt", json!({"text":prompt.content}))?;
                    }
                    Ok(tools)
                });
            match init {
                Ok(tools) => tools,
                Err(error) => {
                    chat_error(&mut self.history, "OpenCode", error);
                    return Ok(TurnOutcome::Finished {
                        settings_changed,
                        succeeded: false,
                    });
                }
            }
        } else {
            Vec::new()
        };
        loop {
            let provider = turn_provider.clone();
            let mut installed_tools =
                if provider.chat_only || self.state.settings.extensions.is_empty() {
                    Vec::new()
                } else {
                    self.registry.tools(mode)
                };
            if let Some(duplicate) = server_tools
                .iter()
                .find(|t| installed_tools.iter().any(|native| native.name == t.name))
            {
                chat_error(
                    &mut self.history,
                    "OpenCode",
                    anyhow::anyhow!("Duplicate tool name: {}", duplicate.name),
                );
                break;
            }
            installed_tools.extend(server_tools.iter().cloned());
            let progress = resumed.as_mut().and_then(|bg| bg.progress.take());
            let mut extra = self.build_turn_context(directory, &draft, mode, &preferences);
            if self.plugins.active {
                match self.plugins.hook("context", json!({})) {
                    Ok(text) => extra.push_str(&text),
                    Err(error) => {
                        chat_error(&mut self.history, "OpenCode", error);
                        break;
                    }
                }
            }
            let (
                input_tokens,
                op_key,
                chat_only,
                reply_started,
                pool_batch,
                canceled,
                env_rx,
                pre_finished_reply,
            ) = if let Some(bg) = resumed.take() {
                (
                    bg.input_tokens,
                    bg.op_key,
                    bg.chat_only,
                    bg.reply_started,
                    bg.pool_batch,
                    bg.canceled,
                    bg.rx,
                    bg.pending_reply,
                )
            } else {
                let messages = self.history.clone();
                let mut prepared = prepare_work_request_with_extensions(
                    &provider,
                    &messages,
                    mode,
                    &extra,
                    &self.wire,
                    &installed_tools,
                );
                if compacted_step != Some(step)
                    && compact::needed_with_measured(
                        &provider,
                        &prepared,
                        self.screen.actual_context_tokens(),
                    )
                {
                    compacted_step = Some(step);
                    match compact::run(
                        &mut self.screen,
                        &provider,
                        directory,
                        &mut self.history,
                        &mut self.wire,
                        compact::Trigger::Auto,
                        &mut self.plugins,
                        |messages, wire| {
                            input_estimate(&prepare_work_request_with_extensions(
                                &provider,
                                messages,
                                mode,
                                &extra,
                                wire,
                                &installed_tools,
                            ))
                        },
                    )? {
                        compact::Outcome::Compacted => {
                            prepared = prepare_work_request_with_extensions(
                                &provider,
                                &self.history,
                                mode,
                                &extra,
                                &self.wire,
                                &installed_tools,
                            );
                        }
                        compact::Outcome::Canceled => break,
                        compact::Outcome::Skipped => {}
                    }
                }
                self.screen
                    .sync_request(&prepared, &provider, &self.history);
                let mut request_plan = match prepared {
                    Ok(plan) => plan,
                    Err(error) => {
                        chat_error(
                            &mut self.history,
                            tr!("Параметры запроса", "Request setup"),
                            error,
                        );
                        break;
                    }
                };
                #[cfg(windows)]
                if self.desktop_access.paused() {
                    self.images.clear();
                    self.screen.desktop_active(false);
                }
                for screenshot in &self.images {
                    attach_image(&provider, &mut request_plan.body, screenshot);
                }
                let input_tokens = request_plan.input_tokens;
                let op_key = self.keys.next_op();
                self.screen.begin_request(op_key, !self.images.is_empty());
                let chat_only = provider.chat_only || mode.greeting;
                let reply_started = std::time::Instant::now();
                let limit = self
                    .state
                    .settings
                    .delegate_limit(provider.connection.id)
                    .max(1);
                let pool_batch = self.pool.for_connection(provider.connection.id, limit);
                let (env_tx, env_rx) = mpsc::channel::<runtime::Envelope>();
                let canceled = self.runtime.spawn_provider_request_pooled(
                    op_key,
                    provider,
                    request_plan,
                    Arc::clone(&pool_batch),
                    env_tx,
                );
                (
                    input_tokens,
                    op_key,
                    chat_only,
                    reply_started,
                    pool_batch,
                    canceled,
                    env_rx,
                    None,
                )
            };
            self.screen.reset_stream_escape();
            self.screen.track("", "");
            let mut last_draw = std::time::Instant::now()
                .checked_sub(std::time::Duration::from_millis(100))
                .unwrap_or_else(std::time::Instant::now);
            let mut needs_draw = true;
            let mut turn_canceled = false;
            let mut switch_to = self.pending_tab_cmd.take();
            let mut open_session_idx: Option<usize> = None;
            let mut parked_command: Option<String> = None;
            let mut delete_active_idx: Option<usize> = None;
            let mut msg_action: Option<(usize, ui::MessageAction)> = None;
            let mut fork_index: Option<usize> = None;
            let mut env_rx = env_rx;
            if pre_finished_reply.is_none() && switch_to.is_none() {
                loop {
                    if self.poll_background_turns()? {
                        self.sync_tab_bar();
                        needs_draw = true;
                    }
                    let report = self
                        .runtime
                        .drain_batch(&env_rx, runtime::EVENT_BATCH_LIMIT);
                    if report.dirty {
                        needs_draw = true;
                    }
                    let done = !self.runtime.accepts(op_key);
                    if done {
                        break;
                    }
                    let frame_due = needs_draw
                        && (!report.hit_limit
                            || last_draw.elapsed() >= std::time::Duration::from_millis(33));
                    let poll_timeout = if report.hit_limit {
                        std::time::Duration::ZERO
                    } else {
                        std::time::Duration::from_millis(8)
                    };
                    let (output_snapshot, reasoning_snapshot, stream_tool) = self
                        .runtime
                        .state(self.session_id)
                        .map(|st| {
                            (
                                st.output.as_str(),
                                st.reasoning.as_str(),
                                st.tool_label.as_deref(),
                            )
                        })
                        .unwrap_or(("", "", None));
                    self.screen.set_stream_tool(stream_tool);
                    let control = self.screen.streaming_step(
                        &self.history,
                        output_snapshot,
                        reasoning_snapshot,
                        &turn_provider.model,
                        directory,
                        poll_timeout,
                        frame_due,
                    )?;
                    if frame_due {
                        last_draw = std::time::Instant::now();
                        needs_draw = false;
                    }
                    match control {
                        ui::StreamControl::Continue => {}
                        ui::StreamControl::Stop => {
                            turn_canceled = true;
                            self.runtime.retire(op_key);
                            break;
                        }
                        ui::StreamControl::OpenModal(req) => {
                            needs_draw = true;
                            let (snap_out, snap_reason, snap_tool) = self
                                .runtime
                                .state(self.session_id)
                                .map(|st| {
                                    (
                                        st.output.clone(),
                                        st.reasoning.clone(),
                                        st.tool_label.clone(),
                                    )
                                })
                                .unwrap_or_default();
                            self.screen.attach_live_modal_stream(ui::LiveModalStream {
                                op_key,
                                rx: Some(env_rx),
                                buffered: Vec::new(),
                                history: self.history.clone(),
                                output: snap_out,
                                reasoning: snap_reason,
                                tool_label: snap_tool,
                                model: turn_provider.model.clone(),
                                directory: directory.to_path_buf(),
                                finished: false,
                                final_drawn: false,
                                last_draw: std::time::Instant::now(),
                            });
                            let modal_res =
                                self.screen.run_live_modal(req, &self.history, directory);
                            let tap = self
                                .screen
                                .detach_live_modal_stream()
                                .expect("live modal stream attached");
                            env_rx = tap.rx.expect("turn live stream rx");
                            for buffered_env in tap.buffered {
                                let _ = self.runtime.dispatch(buffered_env);
                            }
                            match modal_res? {
                                ui::LiveModalOutcome::None => {}
                                ui::LiveModalOutcome::MessageAction { index, action } => {
                                    if matches!(action, ui::MessageAction::Fork) {
                                        fork_index = Some(index);
                                        break;
                                    }
                                    msg_action = Some((index, action));
                                    canceled.store(true, Ordering::Relaxed);
                                    self.runtime.retire(op_key);
                                    break;
                                }
                                ui::LiveModalOutcome::CloseActiveTab => {
                                    self.close_after_turn = true;
                                    turn_canceled = true;
                                    canceled.store(true, Ordering::Relaxed);
                                    self.runtime.retire(op_key);
                                    break;
                                }
                                ui::LiveModalOutcome::Command(cmd) => {
                                    self.screen.defer_command(cmd);
                                }
                            }
                        }
                        ui::StreamControl::Command(command)
                            if tabs::parse_control(&command)
                                == Some(tabs::TabCommand::CloseActive) =>
                        {
                            self.close_after_turn = true;
                            turn_canceled = true;
                            canceled.store(true, Ordering::Relaxed);
                            self.runtime.retire(op_key);
                            break;
                        }
                        ui::StreamControl::Command(command)
                            if tabs::parse_control(&command).is_some_and(|c| {
                                !matches!(
                                    c,
                                    tabs::TabCommand::CloseActive | tabs::TabCommand::PollBg
                                )
                            }) =>
                        {
                            switch_to = tabs::parse_control(&command);
                            break;
                        }
                        ui::StreamControl::Command(command) => {
                            needs_draw = true;
                            let live_scope = catalog::Scope::for_screen(
                                self.recovery,
                                self.planning,
                                catalog::Source::Streaming,
                            );
                            let parsed_live = catalog::route(&command, live_scope);
                            // Park-on-switch commands execute cleanly after parking the active turn.
                            if let Some((
                                key @ ("/new" | "/temporary" | "/fork" | "/archive"),
                                "",
                            )) = parsed_live
                            {
                                parked_command = Some(key.to_owned());
                                break;
                            }
                            let (snap_out, snap_reason, snap_tool) = self
                                .runtime
                                .state(self.session_id)
                                .map(|st| {
                                    (
                                        st.output.clone(),
                                        st.reasoning.clone(),
                                        st.tool_label.clone(),
                                    )
                                })
                                .unwrap_or_default();
                            self.screen.attach_live_modal_stream(ui::LiveModalStream {
                                op_key,
                                rx: Some(env_rx),
                                buffered: Vec::new(),
                                history: self.history.clone(),
                                output: snap_out,
                                reasoning: snap_reason,
                                tool_label: snap_tool,
                                model: turn_provider.model.clone(),
                                directory: directory.to_path_buf(),
                                finished: false,
                                final_drawn: false,
                                last_draw: std::time::Instant::now(),
                            });
                            let handled_res: Result<(
                                bool,
                                Option<LiveSessionOutcome>,
                                Option<tabs::TabCommand>,
                                bool,
                            )> = (|| {
                                if matches!(parsed_live, Some(("/sessions", ""))) {
                                    let out = self.sessions_menu_live(directory, label)?;
                                    return Ok((true, Some(out), None, false));
                                }
                                if self.handle_live_command(
                                    &command,
                                    label,
                                    turn_provider.connection.id,
                                    directory,
                                    &mut settings_changed,
                                )? {
                                    return Ok((true, None, None, false));
                                }
                                if catalog::parse(&command).is_some_and(|(k, _)| k == "/cd") {
                                    let target_arg =
                                        catalog::parse(&command).map_or("", |(_, arg)| arg);
                                    let resolved_dir = if target_arg.is_empty() {
                                        self.screen.pick_directory(
                                            directory,
                                            self.root,
                                            &self.profile.recent,
                                        )
                                    } else {
                                        crate::folders::resolve_directory(directory, target_arg)
                                            .map(Some)
                                    };
                                    match resolved_dir {
                                        Ok(Some(next)) if next.starts_with(&self.bundle) => {
                                            self.screen.notice(tr!(
                                                "Выбери папку вне профиля KarryCode.",
                                                "Choose a folder outside the KarryCode profile."
                                            ));
                                        }
                                        Ok(Some(next)) if next != self.directory => {
                                            match self.screen.busy_cd_menu(&next)? {
                                                ui::BusyCdAction::Stop => {
                                                    self.pending_cd = Some(next);
                                                    return Ok((true, None, None, true));
                                                }
                                                ui::BusyCdAction::Wait => {
                                                    self.pending_cd = Some(next);
                                                    self.screen.notice(tr!(
                                                        "Папка сменится после завершения текущего хода.",
                                                        "Folder will change after the current turn finishes."
                                                    ));
                                                }
                                                ui::BusyCdAction::NewTab => {
                                                    self.pending_new_tab_cd = Some(next);
                                                    return Ok((
                                                        true,
                                                        None,
                                                        Some(tabs::TabCommand::New),
                                                        false,
                                                    ));
                                                }
                                                ui::BusyCdAction::Cancel => {}
                                            }
                                        }
                                        Ok(_) => {}
                                        Err(error) => self.screen.notice(&format!("{error:#}")),
                                    }
                                    return Ok((true, None, None, false));
                                }
                                Ok((false, None, None, false))
                            })();
                            let tap = self
                                .screen
                                .detach_live_modal_stream()
                                .expect("live modal stream attached");
                            env_rx = tap.rx.expect("turn live stream rx");
                            for buffered_env in tap.buffered {
                                let _ = self.runtime.dispatch(buffered_env);
                            }
                            self.flush_default_permission()?;
                            let (handled, session_outcome, cd_tab, stop_for_cd) = handled_res?;
                            if stop_for_cd {
                                turn_canceled = true;
                                canceled.store(true, Ordering::Relaxed);
                                self.runtime.retire(op_key);
                                break;
                            }
                            if let Some(tab_cmd) = cd_tab {
                                switch_to = Some(tab_cmd);
                                break;
                            }
                            if let Some(session_outcome) = session_outcome {
                                match session_outcome {
                                    LiveSessionOutcome::Stay => {}
                                    LiveSessionOutcome::OpenSession(idx) => {
                                        open_session_idx = Some(idx);
                                        break;
                                    }
                                    LiveSessionOutcome::NewSession => {
                                        parked_command = Some("/new".into());
                                        break;
                                    }
                                    LiveSessionOutcome::OpenArchive => {
                                        parked_command = Some("/archive".into());
                                        break;
                                    }
                                    LiveSessionOutcome::DeleteActive(idx) => {
                                        delete_active_idx = Some(idx);
                                        canceled.store(true, Ordering::Relaxed);
                                        self.runtime.retire(op_key);
                                        break;
                                    }
                                }
                                continue;
                            }
                            if !handled {
                                self.screen.defer_command(command);
                            }
                        }
                    }
                }
            }
            self.screen.set_stream_tool(None);
            if let Some(session_index) = delete_active_idx {
                self.runtime.retire(op_key);
                self.images.clear();
                self.screen.reset_stream_escape();
                return Ok(TurnOutcome::DeleteActiveSession {
                    session_index,
                    settings_changed,
                });
            }
            if open_session_idx.is_some() || parked_command.is_some() {
                self.plan = draft;
                let mut parked_resolved = turn_resolved.clone();
                if let Ok(Some(effective)) =
                    self.resolve_effective(directory, self.screen.dialog_mode())
                {
                    parked_resolved.provider.reasoning = effective.provider.reasoning;
                }
                self.bg_turns.insert(
                    self.session_id,
                    BackgroundTurn {
                        op_key,
                        canceled,
                        rx: env_rx,
                        resolved: parked_resolved,
                        turn_mode,
                        input_tokens,
                        reply_started,
                        pool_batch,
                        chat_only,
                        draft_plan: self.plan.clone(),
                        settings_changed,
                        label: label.to_owned(),
                        step,
                        bg_reads: 0,
                        stream_retries,
                        repeated_failure,
                        mode,
                        extra,
                        installed_tools,
                        pending_reply: None,
                        progress: None,
                    },
                );
                if let Some(idx) = open_session_idx {
                    return Ok(TurnOutcome::ParkedOpenSession(idx));
                }
                return Ok(TurnOutcome::ParkedCommand(
                    parked_command.expect("parked command set"),
                ));
            }
            if let Some(index) = fork_index {
                self.plan = draft;
                let mut parked_resolved = turn_resolved.clone();
                if let Ok(Some(effective)) =
                    self.resolve_effective(directory, self.screen.dialog_mode())
                {
                    parked_resolved.provider.reasoning = effective.provider.reasoning;
                }
                self.bg_turns.insert(
                    self.session_id,
                    BackgroundTurn {
                        op_key,
                        canceled,
                        rx: env_rx,
                        resolved: parked_resolved,
                        turn_mode,
                        input_tokens,
                        reply_started,
                        pool_batch,
                        chat_only,
                        draft_plan: self.plan.clone(),
                        settings_changed,
                        label: label.to_owned(),
                        step,
                        bg_reads: 0,
                        stream_retries,
                        repeated_failure,
                        mode,
                        extra,
                        installed_tools,
                        pending_reply: None,
                        progress: None,
                    },
                );
                return Ok(TurnOutcome::ParkedFork { index });
            }
            if let Some((index, action)) = msg_action {
                self.runtime.retire(op_key);
                self.images.clear();
                self.screen.reset_stream_escape();
                return Ok(TurnOutcome::MessageAction {
                    index,
                    action,
                    settings_changed,
                });
            }
            if let Some(tab_cmd) = switch_to {
                self.plan = draft;
                let mut parked_resolved = turn_resolved.clone();
                if let Ok(Some(effective)) =
                    self.resolve_effective(directory, self.screen.dialog_mode())
                {
                    parked_resolved.provider.reasoning = effective.provider.reasoning;
                }
                self.bg_turns.insert(
                    self.session_id,
                    BackgroundTurn {
                        op_key,
                        canceled,
                        rx: env_rx,
                        resolved: parked_resolved,
                        turn_mode,
                        input_tokens,
                        reply_started,
                        pool_batch,
                        chat_only,
                        draft_plan: self.plan.clone(),
                        settings_changed,
                        label: label.to_owned(),
                        step,
                        bg_reads: 0,
                        stream_retries,
                        repeated_failure,
                        mode,
                        extra,
                        installed_tools,
                        pending_reply: None,
                        progress: None,
                    },
                );
                return Ok(TurnOutcome::Parked(tab_cmd));
            }
            settings_changed |=
                self.record_pool_limit(turn_provider.connection.id, pool_batch.as_ref());
            self.runtime.retire(op_key);
            let (output, reasoning, finished_reply, interrupted, err_msg) =
                if let Some(reply) = pre_finished_reply {
                    (String::new(), String::new(), Some(reply), false, None)
                } else if let Some(st) = self.runtime.state_mut(self.session_id) {
                    (
                        std::mem::take(&mut st.output),
                        std::mem::take(&mut st.reasoning),
                        st.finished_reply.take(),
                        st.interrupted,
                        st.error.take().map(|(m, _, _)| m),
                    )
                } else {
                    (String::new(), String::new(), None, false, None)
                };
            if !turn_canceled && self.screen.drain_pending_stop()? {
                turn_canceled = true;
            }
            self.screen.reset_stream_escape();
            self.screen.track(&output, &reasoning);
            if turn_canceled || canceled.load(Ordering::Relaxed) {
                self.images.clear();
                save_partial_reply(&mut self.history, output);
                self.resume_turn = true;
                self.screen.notice(tr!(
                    "Запрос остановлен. /continue — продолжить.",
                    "Request stopped. Use /continue to resume."
                ));
                break;
            }
            let answer = match finished_reply {
                Some(value) => value,
                None => {
                    let estimated = (output.len() + reasoning.len()).div_ceil(4) as u32;
                    self.screen.record_reply(
                        input_tokens,
                        estimated,
                        true,
                        reply_started.elapsed().as_secs_f32(),
                    );
                    if can_retry_interrupted_stream(interrupted, stream_retries, &output) {
                        stream_retries += 1;
                        let delay_ms = STREAM_RETRY_DELAYS_MS
                            [(stream_retries - 1).min(STREAM_RETRY_DELAYS_MS.len() - 1)];
                        self.screen.notice(&trf!(
                            "Поток оборвался. Повторяю текущий запрос ({}/{})…",
                            "The stream disconnected. Retrying the current request ({}/{})…",
                            stream_retries,
                            MAX_STREAM_RETRIES
                        ));
                        self.screen.track("", "");
                        for _ in 0..(delay_ms / 25) {
                            if self.screen.drain_pending_stop()? {
                                turn_canceled = true;
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(25));
                        }
                        if turn_canceled {
                            self.images.clear();
                            self.resume_turn = true;
                            self.screen.notice(tr!(
                                "Запрос остановлен. /continue — продолжить.",
                                "Request stopped. Use /continue to resume."
                            ));
                            break;
                        }
                        continue;
                    }
                    save_partial_reply(&mut self.history, output);
                    self.images.clear();
                    let detail = if interrupted {
                        err_msg.unwrap_or_else(|| InterruptedStream(None).to_string())
                    } else {
                        err_msg.unwrap_or_else(|| "Provider worker stopped".into())
                    };
                    chat_error(
                        &mut self.history,
                        tr!("Ошибка провайдера", "Provider error"),
                        detail,
                    );
                    self.resume_turn = true;
                    self.screen.notice(tr!(
                        "Введи /continue, чтобы продолжить с текущего шага.",
                        "Enter /continue to resume from the current step."
                    ));
                    break;
                }
            };
            if stream_retries > 0 {
                self.screen.notice("");
                stream_retries = 0;
            }
            let native = !answer.calls.is_empty() && !chat_only;
            let mut reasoning_payload = None;
            let mut public_summary = None;
            if progress.is_none() {
                self.images.clear();
                let output_tokens = (answer.content.len()
                    + reasoning.len().max(answer.raw_reasoning.len())
                    + answer
                        .calls
                        .iter()
                        .map(|call| call.arguments.len())
                        .sum::<usize>())
                .div_ceil(4) as u32;
                self.screen.set_turn_model(&turn_provider.model);
                self.screen.complete_request(
                    op_key,
                    context::Measurement::new(
                        &answer.usage,
                        input_tokens,
                        output_tokens,
                        reply_started.elapsed().as_secs_f32(),
                    )
                    .with_replayed_reasoning(turn_provider.uses_deepseek_reasoning()),
                    answer.usage.reasoning,
                );
                reasoning_payload = answer.reasoning.clone();
                public_summary = answer.public_summary.clone();
                if !native || !answer.content.is_empty() {
                    let entry = self.history.len();
                    let fallback = !chat_only && !native && parse_action(&answer.content).is_some();
                    self.history.push(Message {
                        role: if native { "narration" } else { "assistant" }.into(),
                        content: answer.content.clone(),
                        reasoning: reasoning_payload.take(),
                        public_summary: public_summary.take(),
                        ..Default::default()
                    });
                    if !native && !fallback {
                        if self.planning && (!answer.content.trim().is_empty() || !draft.is_empty())
                        {
                            self.proposed_plan = Some(if draft.is_empty() {
                                answer.content.clone()
                            } else {
                                format!("{}\n\n{}", draft.render(), answer.content.trim())
                            });
                            self.screen.notice(tr!(
                                "/code — проверить план.",
                                "/code to review the plan."
                            ));
                        }
                        self.history[entry].receipt = self.screen.finish_turn();
                        if !answer.raw_reasoning.is_empty() {
                            self.wire.insert(entry, answer);
                        }
                        if let Err(error) = self
                            .plugins
                            .hook("event", json!({"type":"session.step.ended"}))
                        {
                            chat_error(&mut self.history, "OpenCode", error);
                        }
                        succeeded = true;
                        break;
                    }
                }
            }

            let result = self.tool_round(ToolRound {
                answer,
                progress,
                native,
                reasoning: reasoning_payload,
                public_summary,
                directory,
                label,
                turn_provider,
                mode,
                installed_tools: &installed_tools,
                draft: &mut draft,
                repeated_failure: &mut repeated_failure,
            })?;
            let canceled_tool = match result {
                actions::RoundOutcome::Switch(tab_cmd, pending) => {
                    let (answer, progress) = *pending;
                    self.plan = draft;
                    self.bg_turns.insert(
                        self.session_id,
                        BackgroundTurn {
                            op_key,
                            canceled,
                            rx: env_rx,
                            resolved: turn_resolved.clone(),
                            turn_mode,
                            input_tokens,
                            reply_started,
                            pool_batch,
                            chat_only,
                            draft_plan: self.plan.clone(),
                            settings_changed,
                            label: label.to_owned(),
                            step,
                            bg_reads: 0,
                            stream_retries,
                            repeated_failure,
                            mode,
                            extra,
                            installed_tools,
                            pending_reply: Some(answer),
                            progress: Some(progress),
                        },
                    );
                    return Ok(TurnOutcome::Parked(tab_cmd));
                }
                actions::RoundOutcome::Done { canceled, changed } => {
                    settings_changed |= changed;
                    canceled
                }
            };
            if let Some((index, action)) = self.pending_message_action.take() {
                self.images.clear();
                return Ok(TurnOutcome::MessageAction {
                    index,
                    action,
                    settings_changed,
                });
            }
            if canceled_tool {
                self.resume_turn = true;
                self.screen.notice(tr!(
                    "Шаг остановлен. /tasks — прогресс, /continue — продолжить.",
                    "Step stopped. Use /tasks for progress or /continue to resume."
                ));
                break;
            }
            if let Err(error) = self
                .plugins
                .hook("event", json!({"type":"session.step.ended"}))
            {
                chat_error(&mut self.history, "OpenCode", error);
                break;
            }
            if self.screen.has_after_step_queued() {
                succeeded = true;
                break;
            }
            step += 1;
            if repeated_failure
                .as_ref()
                .is_some_and(|(_, _, count)| *count >= MAX_CONSECUTIVE_SAME_FAILURES)
            {
                self.resume_turn = true;
                self.screen.notice(tr!(
                    "Агент зациклился на одной и той же ошибке. /continue — продолжить.",
                    "Agent repeated the same failing call too many times. Use /continue to resume."
                ));
                break;
            }
        }

        self.plan = draft;
        Ok(TurnOutcome::Finished {
            settings_changed,
            succeeded,
        })
    }

    /// Handles UI commands/buttons that can execute immediately while an LLM stream or tool is
    /// running (model/provider/reasoning/search/theme/settings/status/permissions/desktop).
    /// Returns `Ok(true)` when handled, `Ok(false)` when the caller should handle `/cd` or defer.
    pub(super) fn handle_live_command(
        &mut self,
        command: &str,
        label: &str,
        connection: u32,
        directory: &Path,
        settings_changed: &mut bool,
    ) -> Result<bool> {
        #[cfg(windows)]
        if command == desktop::PAUSE_COMMAND || (!self.recovery && command == "/computer") {
            if command == desktop::PAUSE_COMMAND {
                self.desktop_access.pause();
                self.screen.notice(tr!(
                    "Пауза. Возобновить через /computer.",
                    "Paused. Resume via /computer."
                ));
            } else if !self
                .desktop_access
                .menu(&mut self.screen, self.state.settings.desktop)?
            {
                return Ok(true);
            }
            self.desktop = None;
            self.desktop_owner = None;
            self.screen.desktop_active(false);
            self.images.clear();
            return Ok(true);
        }
        #[cfg(windows)]
        if command == desktop::STOP_COMMAND {
            self.desktop = None;
            self.desktop_access.stop();
            self.desktop_owner = None;
            self.screen.desktop_active(false);
            self.images.clear();
            self.screen
                .notice(tr!("Управление остановлено.", "Window control stopped."));
            return Ok(true);
        }
        if self.recovery && !recovery_allows(command) {
            self.screen.notice(tr!(
                "Команда выключена в безопасном запуске.",
                "Command disabled in recovery mode."
            ));
            return Ok(true);
        }
        if self.planning && !permissions::plan_allows_command(command) {
            self.screen.notice(tr!(
                "Команда недоступна в /plan.",
                "Command unavailable in /plan."
            ));
            return Ok(true);
        }
        match catalog::route(
            command,
            catalog::Scope::for_screen(self.recovery, self.planning, catalog::Source::Streaming),
        ) {
            Some((
                "/theme" | "/setting" | "/overview" | "/header" | "/tasks" | "/tools" | "/agents"
                | "/config" | "/update",
                "",
            )) => {
                self.command(command, label, Some(connection))?;
                Ok(true)
            }
            Some(("/skills", "")) => {
                self.skills = skills::discover(directory, self.root);
                self.registry.skills(&mut self.skills);
                self.screen.skills(&self.skills)?;
                Ok(true)
            }
            Some(("/model", arg)) if arg.eq_ignore_ascii_case("default") => {
                self.choice = None;
                *settings_changed = true;
                self.screen.notice(tr!(
                    "Модель вернётся к настройкам конфига со следующего сообщения.",
                    "Model selection resets to configuration on the next message."
                ));
                Ok(true)
            }
            Some(("/status", "")) => {
                self.screen.status_panel(label, directory)?;
                Ok(true)
            }
            Some(("/permissions", "")) => {
                self.screen.permissions_menu()?;
                Ok(true)
            }
            Some(("/help", "")) => {
                self.screen.help()?;
                Ok(true)
            }
            Some((key @ ("/model" | "/provider"), "")) => {
                let old_choice = self.choice.clone();
                let old_collapsed = self.state.settings.collapsed_model_providers.clone();
                let edited = edit_agent_settings(
                    &mut self.screen,
                    &mut self.state,
                    &mut self.history,
                    key,
                    &mut self.model_files,
                    &mut self.choice,
                )?;
                let collapsed_changed =
                    self.state.settings.collapsed_model_providers != old_collapsed;
                if edited || old_choice != self.choice || collapsed_changed {
                    *settings_changed = true;
                    if edited || old_choice != self.choice {
                        self.screen.notice(tr!(
                            "Настройки подключения и модели применятся со следующего сообщения.",
                            "Connection and model settings apply to the next message."
                        ));
                    }
                }
                Ok(true)
            }
            Some(("/reasoning", "")) => {
                if let Ok(Some(resolved)) =
                    self.resolve_effective(directory, self.screen.dialog_mode())
                    && let Some(pick) =
                        choose_reasoning(&mut self.screen, &resolved, !self.recovery)?
                {
                    match pick {
                        ui::ReasoningPick::Level(level) => {
                            *settings_changed |= live_reasoning(
                                &mut self.screen,
                                &resolved,
                                &mut self.efforts,
                                level,
                            );
                        }
                        ui::ReasoningPick::EditLevels => {
                            if edit_available_reasoning(
                                &mut self.screen,
                                &mut self.state,
                                &mut self.model_files,
                                &mut self.history,
                                &resolved,
                            )? {
                                *settings_changed = true;
                                self.screen.notice(tr!(
                                    "Доступные уровни сохранены и применятся со следующего сообщения.",
                                    "Available levels saved and apply to the next message."
                                ));
                            }
                        }
                    }
                }
                Ok(true)
            }
            Some(("/reasoning", value)) => {
                if let Some(level) = Reasoning::parse(value) {
                    if let Ok(Some(resolved)) =
                        self.resolve_effective(directory, self.screen.dialog_mode())
                    {
                        *settings_changed |=
                            live_reasoning(&mut self.screen, &resolved, &mut self.efforts, level);
                    }
                } else {
                    self.screen.notice(tr!(
                        "Неизвестный уровень рассуждения.",
                        "Unknown reasoning level."
                    ));
                }
                Ok(true)
            }
            Some(("/search", "")) => {
                if search_menu(&mut self.screen, &mut self.state.web, &mut self.history)? {
                    save(self.profile.work.path(), &self.state)?;
                    self.profile.save_background()?;
                }
                Ok(true)
            }
            Some(("/search", query)) => {
                show_web_search(&mut self.screen, &self.state.web, &mut self.history, query)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn interrupted_stream_retries_bounded_even_when_reasoning_was_streamed() {
        assert!(can_retry_interrupted_stream(true, 0, ""));
        assert!(can_retry_interrupted_stream(true, 1, "\n  \t"));
        assert!(can_retry_interrupted_stream(true, 2, "   "));
        assert!(!can_retry_interrupted_stream(true, 3, ""));
        assert!(!can_retry_interrupted_stream(false, 0, ""));
        assert!(!can_retry_interrupted_stream(
            true,
            0,
            "partial visible text"
        ));
    }
}

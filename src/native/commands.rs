use super::actions::review_changes;
use super::agent::{Agent, restore_appearance};
use super::*;

pub(super) enum Flow {
    Next,
    Quit,
    Turn(Option<String>),
}

impl Agent<'_> {
    pub(super) fn command(
        &mut self,
        command: &str,
        label: &str,
        current_connection: Option<u32>,
    ) -> Result<Flow> {
        let directory_copy = self.directory.clone();
        let directory = directory_copy.as_path();
        let preferences = self.preferences();
        let mut implementation = None;
        #[cfg(windows)]
        if command == desktop::PAUSE_COMMAND {
            self.desktop_access.pause();
            self.desktop = None;
            self.desktop_owner = None;
            self.images.clear();
            self.screen.desktop_active(false);
            self.screen.notice(tr!(
                "Пауза. Возобновить через /computer.",
                "Paused. Resume via /computer."
            ));
            return Ok(Flow::Next);
        }
        #[cfg(windows)]
        if command == desktop::STOP_COMMAND {
            self.desktop = None;
            self.desktop_access.stop();
            self.desktop_owner = None;
            self.images.clear();
            self.screen.desktop_active(false);
            self.screen
                .notice(tr!("Управление остановлено.", "Window control stopped."));
            return Ok(Flow::Next);
        }
        if command.starts_with("/skill ") {
            return Ok(Flow::Turn(None));
        }
        if !self.recovery
            && let Some((mode_cmd, _)) = catalog::extract_inline_mode_command(command)
        {
            let enable_plan = mode_cmd == "/plan";
            if enable_plan {
                self.planning = true;
                self.proposed_plan = None;
                self.resume_turn = false;
                self.screen.set_planning(true);
            } else if self.planning {
                self.planning = false;
                self.screen.set_planning(false);
            }
            return Ok(Flow::Turn(None));
        }
        let (cmd_key, cmd_arg) = if command.starts_with('/') {
            match catalog::parse(command) {
                Some(parsed) => parsed,
                None => {
                    self.screen.notice(tr!(
                        "Неизвестная команда. /help — справка.",
                        "Unknown command. /help lists commands."
                    ));
                    return Ok(Flow::Next);
                }
            }
        } else {
            ("", "")
        };
        match (cmd_key, cmd_arg) {
            ("/computer", _) => {
                #[cfg(windows)]
                if self
                    .desktop_access
                    .menu(&mut self.screen, self.state.settings.desktop)?
                {
                    self.desktop = None;
                    self.desktop_owner = None;
                    self.images.clear();
                    self.screen.desktop_active(false);
                }
                #[cfg(not(windows))]
                self.screen.notice(tr!(
                    "Управление доступно в Windows.",
                    "Computer Use requires Windows."
                ));
                return Ok(Flow::Next);
            }
            ("/setting", _) => {
                #[cfg(windows)]
                let paused = self.desktop_access.paused();
                #[cfg(not(windows))]
                let paused = false;
                match settings::menu(
                    &mut self.screen,
                    &mut self.state,
                    &mut self.theme,
                    settings::MenuContext {
                        work: self.profile.work.path(),
                        root: self.root,
                        packs: (!self.safe_ui).then_some(self.packs.as_slice()),
                        connection: current_connection,
                    },
                    paused,
                    |screen, state| {
                        let label = if current_connection.is_some() {
                            label
                        } else {
                            no_model_label(state)
                        };
                        screen.redraw_language(&self.history, label, directory)
                    },
                ) {
                    Ok(resume_desktop) => {
                        #[cfg(windows)]
                        if resume_desktop || !self.state.settings.desktop {
                            self.desktop_access.resume();
                            self.desktop = None;
                            self.screen.desktop_active(false);
                            self.images.clear();
                        }
                        #[cfg(not(windows))]
                        let _ = resume_desktop;
                        self.profile.save_background()?;
                    }
                    Err(error) => self.screen.notice(&format!("{error:#}")),
                }
                return Ok(Flow::Next);
            }
            ("/tasks", _) => {
                self.screen.tasks_panel()?;
                return Ok(Flow::Next);
            }
            ("/creator", _) => {
                if self.diagnose || self.screen.dialog_mode() == DialogMode::Chat {
                    self.screen.notice(tr!(
                        "Для Creator выбери режим агента и /code.",
                        "Switch to Agent and /code for Creator."
                    ));
                } else {
                    self.authoring = !self.authoring;
                    if self.authoring {
                        self.screen.localized_notice(
                            "Creator включён. Опиши инструмент, скилл или оформление, которое хочешь добавить.",
                            "Creator is on. Describe the tool, skill or appearance you want to add.",
                        );
                    } else {
                        self.screen
                            .notice(tr!("Creator выключен.", "Creator is off."));
                    }
                }
                return Ok(Flow::Next);
            }
            ("/plugins" | "/extensions", _) => {
                let change = if cmd_key == "/plugins" {
                    plugins::menu(
                        &mut self.screen,
                        self.root,
                        directory,
                        &mut self.state.settings,
                        &mut self.hub,
                    )
                } else {
                    extensions::menu(
                        &mut self.screen,
                        self.root,
                        directory,
                        &mut self.state.settings.extensions,
                        &self.registry,
                    )
                };
                match change {
                    Ok(true) => {
                        self.plugins
                            .retain_approved(&self.state.settings.plugins, directory);
                        for tab in self.tab_states.values_mut() {
                            tab.plugins
                                .retain_approved(&self.state.settings.plugins, &tab.directory);
                        }
                        save(self.profile.work.path(), &self.state)?;
                        self.profile.save_background()?;
                        self.registry = extensions::Registry::load(
                            self.root,
                            directory,
                            &self.state.settings.extensions,
                        );
                        self.clear_workspace_pool();
                        self.skills = skills::discover(directory, self.root);
                        self.registry.skills(&mut self.skills);
                        if !self.safe_ui {
                            self.packs = self.registry.appearances();
                            restore_appearance(
                                &mut self.screen,
                                &self.packs,
                                &self.state.settings,
                            )?;
                        }
                    }
                    Ok(false) => {}
                    Err(error) => chat_error(
                        &mut self.history,
                        tr!("Ошибка расширения", "Extension error"),
                        format_args!("{error:#}"),
                    ),
                }
                return Ok(Flow::Next);
            }
            ("/config", _) => {
                let revision =
                    model_config::accept_project(&mut self.screen, &mut self.state, directory);
                match revision {
                    Ok(true) => {
                        self.wire.clear();
                        self.images.clear();
                        save(self.profile.work.path(), &self.state)?;
                        self.profile.save_background()?;
                    }
                    Err(error) => chat_error(
                        &mut self.history,
                        tr!("Конфиг проекта", "Project configuration"),
                        format_args!("{error:#}"),
                    ),
                    _ => {}
                }
                let effective = match self.resolve_effective(directory, self.screen.dialog_mode()) {
                    Ok(Some(resolved)) => {
                        let model = resolved.provider;
                        let out_label = model
                            .explicit_output_limit()
                            .map_or_else(|| tr!("авто", "auto").to_owned(), |v| v.to_string());
                        format!(
                            "{} / {} · {} · {} / {} / {}",
                            model.connection.name,
                            model.model,
                            model.reasoning.identifier(),
                            model.context,
                            model.input_limit(),
                            out_label
                        )
                    }
                    Ok(None) => no_model_label(&self.state).into(),
                    Err(error) => format!("{error:#}"),
                };
                let error = self.last_config_error.as_deref().unwrap_or("");
                self.screen.report(
                    tr!("Конфигурация моделей", "Model configuration"),
                    &trf!(
                        "Профиль: {}\nПроект: {}\nТекущая модель: {effective}\n{error}",
                        "Profile: {}\nProject: {}\nEffective model: {effective}\n{error}",
                        self.model_files.location().display(),
                        model_config::project_path(directory).display()
                    ),
                )?;
                return Ok(Flow::Next);
            }
            ("/cd", target) => {
                let selected = if target.is_empty() {
                    self.screen
                        .pick_directory(directory, self.root, &self.profile.recent)
                } else {
                    crate::folders::resolve_directory(directory, target).map(Some)
                };
                match selected {
                    Ok(Some(next)) if next.starts_with(&self.bundle) => {
                        self.screen.notice(tr!(
                            "Выбери папку вне профиля KarryCode.",
                            "Choose a folder outside the KarryCode profile."
                        ));
                    }
                    Ok(Some(next)) if next != self.directory => {
                        self.apply_directory_change(next)?;
                    }
                    Ok(_) => {}
                    Err(error) => self.screen.notice(&format!("{error:#}")),
                }
                return Ok(Flow::Next);
            }
            ("/agents", _) => {
                if settings::subagents_menu(&mut self.screen, &mut self.state, current_connection)?
                {
                    save(self.profile.work.path(), &self.state)?;
                    self.profile.save_background()?;
                }
                return Ok(Flow::Next);
            }
            ("/theme", _) => {
                match settings::appearance_menu(
                    &mut self.screen,
                    &mut self.state.settings,
                    &mut self.theme,
                    self.profile.work.path(),
                    (!self.safe_ui).then_some(self.packs.as_slice()),
                ) {
                    Ok(true) => {
                        save(self.profile.work.path(), &self.state)?;
                        self.profile.save_background()?;
                        self.screen
                            .redraw_language(&self.history, label, directory)?;
                    }
                    Ok(false) => {}
                    Err(error) => self.screen.notice(&format!("{error:#}")),
                }
                return Ok(Flow::Next);
            }
            ("/header", _) => {
                self.screen.toggle_header();
                return Ok(Flow::Next);
            }
            ("/overview", _) => {
                self.screen.toggle_overview(label, directory)?;
                return Ok(Flow::Next);
            }
            ("/plan", _) if self.planning => {
                self.proposed_plan = None;
                self.plan.cancel_draft();
                self.planning = false;
                self.resume_turn = false;
                self.screen.set_planning(false);
                self.screen
                    .notice(tr!("План не принят.", "Plan not accepted."));
                if !self.temporary {
                    let idx = self.sync_session_index();
                    self.state.sessions[idx].proposal = None;
                    self.state.sessions[idx].plan = self.plan.clone();
                    save(self.profile.work.path(), &self.state)?;
                    self.profile.save_background()?;
                }
                return Ok(Flow::Next);
            }
            ("/plan", arg) if arg.eq_ignore_ascii_case("cancel") => {
                self.screen
                    .notice(tr!("Нет активного плана.", "No active plan."));
                return Ok(Flow::Next);
            }
            ("/plan", _) => {
                self.proposed_plan = None;
                self.resume_turn = false;
                self.images.clear();
                self.planning = true;
                self.diagnose = false;
                self.screen.set_planning(true);
                self.screen.notice("");
                return Ok(Flow::Next);
            }
            ("/model", arg) if arg.eq_ignore_ascii_case("default") => {
                self.choice = None;
                self.wire.clear();
                self.images.clear();
                if !self.temporary {
                    let idx = self.sync_session_index();
                    self.state.sessions[idx].model = None;
                    save(self.profile.work.path(), &self.state)?;
                    self.profile.save_background()?;
                }
                self.screen.notice(tr!(
                    "Модель выбирается из конфига.",
                    "Model selection follows configuration."
                ));
                return Ok(Flow::Next);
            }
            ("/exit", _) => return Ok(Flow::Quit),
            ("/undo", _) => {
                if self.diagnose {
                    self.screen.notice(tr!(
                        "Переключись в /code для отмены правок.",
                        "Switch to /code to revert changes."
                    ));
                } else if let Some(change) = self.batch_undo.take() {
                    let undo_base = self.undo_baseline.take();
                    let mut effective_undo_base = undo_base.clone().unwrap_or_default();
                    for file in change.files() {
                        let _ = effective_undo_base.remember_if_absent(change.root(), &file.path);
                    }
                    if self.screen.review(
                        tr!("Отменить изменения", "Revert changes"),
                        &change.preview(),
                    )? {
                        match self.writes.apply(&effective_undo_base, &change) {
                            Ok(redo) => {
                                let _ = self.baseline.record_batch_after(&change);
                                self.notify_stale_tabs(&change);
                                self.screen.record_applied_batch(&redo);
                                self.screen
                                    .notice(tr!("Изменения отменены.", "Changes reverted."));
                            }
                            Err(error) => {
                                self.batch_undo = Some(change);
                                self.undo_baseline = undo_base;
                                if let Some(conflict) = error.downcast_ref::<writes::Conflict>() {
                                    loop {
                                        match self.screen.resolve_conflict(conflict)? {
                                            ui::ConflictAction::Compare => {
                                                self.screen.report(
                                                    tr!(
                                                        "Сравнение трёх версий",
                                                        "Three-way comparison"
                                                    ),
                                                    &conflict.three_way_preview(),
                                                )?;
                                            }
                                            ui::ConflictAction::Refresh
                                            | ui::ConflictAction::Cancel
                                            | ui::ConflictAction::StopTurn => {
                                                self.screen.notice(tr!(
                                                    "Отмена остановлена: файл изменился после записи.",
                                                    "Undo stopped: file changed after it was written."
                                                ));
                                                break;
                                            }
                                        }
                                    }
                                } else {
                                    self.screen.notice(&error.to_string());
                                }
                            }
                        }
                    } else {
                        self.batch_undo = Some(change);
                        self.undo_baseline = undo_base;
                    }
                }
                return Ok(Flow::Next);
            }
            ("/help", _) => {
                self.screen.help()?;
                return Ok(Flow::Next);
            }
            ("/model" | "/provider", _) => {
                let before = self.state.active_provider(DialogMode::Agent);
                let old_choice = self.choice.clone();
                let old_collapsed = self.state.settings.collapsed_model_providers.clone();
                let changed = edit_agent_settings(
                    &mut self.screen,
                    &mut self.state,
                    &mut self.history,
                    cmd_key,
                    &mut self.model_files,
                    &mut self.choice,
                )?;
                let collapsed_changed =
                    self.state.settings.collapsed_model_providers != old_collapsed;
                if changed || old_choice != self.choice || collapsed_changed {
                    if self.state.active_provider(DialogMode::Agent) != before
                        || old_choice != self.choice
                    {
                        self.wire.clear();
                        self.images.clear();
                    }
                    if !self.temporary {
                        let idx = self.sync_session_index();
                        self.state.sessions[idx].model = self.choice.clone();
                    }
                    save(self.profile.work.path(), &self.state)?;
                    self.profile.save_background()?;
                    if cmd_key == "/model" && changed {
                        self.screen
                            .notice(tr!("Список моделей сохранён.", "Models saved."));
                    } else if !changed && !collapsed_changed {
                        self.screen.notice("");
                    }
                }
                return Ok(Flow::Next);
            }
            ("/skills", _) => {
                self.skills = skills::discover(directory, self.root);
                self.registry.skills(&mut self.skills);
                let options = [
                    tr!("Посмотреть скиллы", "Browse skills").into(),
                    tr!("Использовать скилл", "Use a skill").into(),
                ];
                match self.screen.choose(tr!("Скиллы", "Skills"), &options)? {
                    Some(0) => self.screen.skills(&self.skills)?,
                    Some(1) => {
                        let choices: Vec<_> = self
                            .skills
                            .skills
                            .iter()
                            .map(|skill| skill.name.clone())
                            .collect();
                        if let Some(chosen) = self
                            .screen
                            .choose(tr!("Использовать скилл", "Use a skill"), &choices)?
                            && let Some(task) = self
                                .screen
                                .ask_text(tr!("Задача для скилла", "Task for the skill"), false)?
                        {
                            self.screen
                                .stage_input(format!("/skill {} {task}", choices[chosen]));
                        }
                    }
                    _ => {}
                }
                return Ok(Flow::Next);
            }
            ("/mcp", _) => {
                loop {
                    let statuses = self.hub.statuses().to_vec();
                    let tools = self.hub.tools();
                    let candidates = self.hub.candidates(directory);
                    match self.screen.mcp(&statuses, &tools, &candidates)? {
                        ui::McpAction::Close => break,
                        ui::McpAction::Restart => {
                            self.hub.restart(directory);
                            let summary = self.hub.summary();
                            self.screen.notice(&summary);
                        }
                        ui::McpAction::Approve(entry) => {
                            if let Some(config) = self.hub.pending(entry).cloned()
                                && self.screen.review(
                                    &trf!("Запустить MCP: {}", "Start MCP: {}", config.name),
                                    &config.approval_preview(),
                                )?
                            {
                                self.screen
                                    .busy(tr!("Запускаю MCP-серверы…", "Starting MCP servers…"))?;
                                self.hub.approve(directory, config);
                            }
                        }
                        ui::McpAction::Import(indices) => {
                            let selected: Vec<mcp::Candidate> = indices
                                .iter()
                                .filter_map(|entry| candidates.get(*entry))
                                .cloned()
                                .collect();
                            match self.hub.import(directory, &selected) {
                                Ok(message) => self.screen.notice(&message),
                                Err(error) => self.screen.notice(&error.to_string()),
                            }
                        }
                    }
                }
                return Ok(Flow::Next);
            }
            ("/reasoning", "") => {
                match self.resolve_effective(directory, self.screen.dialog_mode()) {
                    Ok(Some(resolved)) => {
                        if let Some(pick) =
                            choose_reasoning(&mut self.screen, &resolved, !self.recovery)?
                        {
                            match pick {
                                ui::ReasoningPick::Level(level) => {
                                    match set_session_reasoning(&resolved, &mut self.efforts, level)
                                    {
                                        Ok(()) => {
                                            if !self.temporary {
                                                let idx = self.sync_session_index();
                                                self.state.sessions[idx].efforts =
                                                    self.efforts.clone();
                                                save(self.profile.work.path(), &self.state)?;
                                                self.profile.save_background()?;
                                            }
                                            self.screen.notice("");
                                        }
                                        Err(error) => self.screen.notice(&error.to_string()),
                                    }
                                }
                                ui::ReasoningPick::EditLevels => {
                                    if edit_available_reasoning(
                                        &mut self.screen,
                                        &mut self.state,
                                        &mut self.model_files,
                                        &mut self.history,
                                        &resolved,
                                    )? {
                                        save(self.profile.work.path(), &self.state)?;
                                        self.profile.save_background()?;
                                        self.screen.notice(tr!(
                                            "Доступные уровни рассуждений сохранены.",
                                            "Available reasoning levels saved."
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    Ok(None) => self
                        .screen
                        .notice(tr!("Выбери модель в /model.", "Choose a model in /model.")),
                    Err(error) => self.screen.notice(&format!("{error:#}")),
                }
                return Ok(Flow::Next);
            }
            ("/reasoning", value) => {
                match Reasoning::parse(value) {
                    Some(level) => {
                        match self.resolve_effective(directory, self.screen.dialog_mode()) {
                            Ok(Some(resolved)) => {
                                match set_session_reasoning(&resolved, &mut self.efforts, level) {
                                    Ok(()) => {
                                        if !self.temporary {
                                            let idx = self.sync_session_index();
                                            self.state.sessions[idx].efforts = self.efforts.clone();
                                            save(self.profile.work.path(), &self.state)?;
                                            self.profile.save_background()?;
                                        }
                                        self.screen.notice(&trf!(
                                            "Reasoning: {}",
                                            "Reasoning: {}",
                                            level.label()
                                        ));
                                    }
                                    Err(error) => self.screen.notice(&error.to_string()),
                                }
                            }
                            Ok(None) => self.screen.notice(tr!(
                                "Выбери модель в /model.",
                                "Choose a model in /model."
                            )),
                            Err(error) => self.screen.notice(&format!("{error:#}")),
                        }
                    }
                    None => self.screen.notice(tr!(
                        "Уровни: default, off, low, medium, high, xhigh, max, ultra",
                        "Levels: default, off, low, medium, high, xhigh, max, ultra"
                    )),
                }
                return Ok(Flow::Next);
            }
            ("/init", _) => {
                match init_document(directory) {
                    Ok(Some((path, content))) => {
                        let mut prep_base = self.baseline.clone();
                        let rel = Path::new("AGENTS.md");
                        let _ = prep_base.remember_if_absent(directory, rel);
                        match changes::Batch::prepare(
                            directory,
                            vec![changes::Change::Create {
                                path: rel.to_path_buf(),
                                content: content.clone(),
                            }],
                        ) {
                            Ok(batch) => {
                                if self
                                    .screen
                                    .review(tr!("Новый AGENTS.md", "New AGENTS.md"), &content)?
                                {
                                    match self.writes.apply(&prep_base, &batch) {
                                        Ok(undo) => {
                                            let _ = self.baseline.record_batch_after(&batch);
                                            let mut undo_base = writes::Baseline::default();
                                            let _ = undo_base.record_batch_after(&batch);
                                            self.screen.record_applied_batch(&undo);
                                            self.notify_stale_tabs(&batch);
                                            self.batch_undo = Some(undo);
                                            self.undo_baseline = Some(undo_base);
                                            self.screen.notice(&trf!(
                                                "Создан {}",
                                                "Created {}",
                                                path.display()
                                            ));
                                        }
                                        Err(error) => self.screen.notice(&error.to_string()),
                                    }
                                }
                            }
                            Err(error) => self.screen.notice(&error.to_string()),
                        }
                    }
                    Ok(None) => self.screen.notice(tr!(
                        "AGENTS.md уже существует. Открой его в редакторе.",
                        "AGENTS.md already exists. Open it in an editor."
                    )),
                    Err(error) => self.screen.notice(&error.to_string()),
                }
                return Ok(Flow::Next);
            }
            ("/diagnose", _) => {
                self.diagnose = true;
                return Ok(Flow::Next);
            }
            ("/code", _) => {
                if self.planning {
                    let Some(proposal) = self.proposed_plan.as_deref() else {
                        self.screen.notice(tr!(
                            "Сначала получи план или введи /plan cancel.",
                            "Get a plan first or enter /plan cancel."
                        ));
                        return Ok(Flow::Next);
                    };
                    if !matches!(
                        self.resolve_effective(directory, self.screen.dialog_mode()),
                        Ok(Some(_))
                    ) {
                        self.screen.notice(tr!(
                            "Проверь подключение и модель через /config.",
                            "Check the connection and model through /config."
                        ));
                        return Ok(Flow::Next);
                    }
                    let review = proposal.to_owned();
                    if !self.screen.review_plan(&review)? {
                        return Ok(Flow::Next);
                    }
                    if self.screen.dialog_mode() == DialogMode::Chat {
                        self.screen.notice(tr!(
                            "Реализация недоступна в режиме «Только чат».",
                            "Implementation is not available in Chat only mode."
                        ));
                        return Ok(Flow::Next);
                    }
                    self.plan.approve();
                    self.proposed_plan = None;
                    implementation = Some(review);
                    self.planning = false;
                    self.resume_turn = false;
                    self.screen.set_planning(false);
                    self.screen.notice("");
                }
                self.diagnose = false;
                if implementation.is_none() {
                    return Ok(Flow::Next);
                }
            }
            ("/new", _) => {
                let (project, portable) = project_location(&self.bundle, directory);
                let id = tabs::fresh_id()?;
                let now = now_unix_secs();
                self.stash_active_tab();
                self.state.sessions.push(Session {
                    id: Some(tabs::format_id(id)),
                    project,
                    portable,
                    messages: vec![],
                    mode: DialogMode::Agent,
                    created_at: (now > 0).then_some(now),
                    updated_at: (now > 0).then_some(now),
                    ..Default::default()
                });
                self.tabs.open(id);
                let st = tabs::TabState::fresh(id, self.directory.clone(), false)
                    .with_permission_mode(self.state.settings.default_permission_mode);
                self.tab_states.insert(id, st);
                self.activate_tab_state(id)?;
                self.sync_tab_bar();
                self.screen
                    .tool_background(&self.history, label, directory)?;
                save(self.profile.work.path(), &self.state)?;
                self.profile.save_background()?;
                return Ok(Flow::Next);
            }
            ("/sessions", _) => {
                self.sessions_menu(directory, label)?;
                return Ok(Flow::Next);
            }
            ("/fork", _) => {
                self.fork_conversation(None, directory)?;
                return Ok(Flow::Next);
            }
            ("/archive", _) => {
                self.archive_menu(directory, label)?;
                return Ok(Flow::Next);
            }
            ("/update", _) => {
                self.update_menu()?;
                return Ok(Flow::Next);
            }
            ("/temporary", _) => {
                self.stash_active_tab();
                let id = tabs::fresh_id()?;
                self.tabs.open(id);
                let st = tabs::TabState::fresh(id, self.directory.clone(), true)
                    .with_permission_mode(self.state.settings.default_permission_mode);
                self.tab_states.insert(id, st);
                self.activate_tab_state(id)?;
                self.sync_tab_bar();
                self.screen.notice("");
                return Ok(Flow::Next);
            }
            ("/clear", _) => {
                if (!self.history.is_empty()
                    || !self.plan.is_empty()
                    || self.proposed_plan.is_some())
                    && !self.screen.confirm_clear_conversation()?
                {
                    return Ok(Flow::Next);
                }
                self.history.clear();
                self.title = None;
                self.pending_titles.remove(&self.session_id);
                self.wire.clear();
                self.images.clear();
                self.proposed_plan = None;
                self.plan = work_plan::WorkPlan::default();
                self.results = project_tools::Results::default();
                self.last_check = None;
                self.resume_turn = false;
                let mode = self.screen.dialog_mode();
                #[cfg(windows)]
                {
                    self.desktop_access.reset_chat();
                    self.desktop = None;
                    self.screen.desktop_active(false);
                }
                self.screen.reset_conversation();
                self.screen.set_dialog_mode(mode);
                if !self.temporary {
                    let idx = self.sync_session_index();
                    self.state.sessions[idx].title = None;
                    self.state.sessions[idx].messages.clear();
                    self.state.sessions[idx].plan = self.plan.clone();
                    self.state.sessions[idx].proposal = None;
                    self.state.sessions[idx].results.clear();
                    self.state.sessions[idx].touch(now_unix_secs());
                    save(self.profile.work.path(), &self.state)?;
                    self.profile.save_background()?;
                }
                return Ok(Flow::Next);
            }
            ("/compact", _) => {
                let Ok(Some(resolved)) =
                    self.resolve_effective(directory, self.screen.dialog_mode())
                else {
                    self.screen
                        .notice(tr!("Выбери модель в /model.", "Choose a model in /model."));
                    return Ok(Flow::Next);
                };
                let provider = resolved.provider;
                let mut mode = self
                    .state
                    .request_mode(&provider, self.diagnose, self.planning);
                mode.headless = self.screen.is_headless();
                mode.creator = self.authoring && !self.diagnose && !self.planning;
                mode.browser = self.browser_enabled;
                mode.mcp = !self.hub.tools().is_empty();
                let ext_tools = if provider.chat_only || self.recovery {
                    Vec::new()
                } else {
                    self.registry.tools(mode)
                };
                let extra = self.build_turn_context(directory, &self.plan, mode, &preferences);
                let outcome = compact::run(
                    &mut self.screen,
                    &provider,
                    directory,
                    &mut self.history,
                    &mut self.wire,
                    compact::Trigger::Manual,
                    &mut self.plugins,
                    |messages, wire| {
                        input_estimate(&prepare_work_request_with_extensions(
                            &provider, messages, mode, &extra, wire, &ext_tools,
                        ))
                    },
                )?;
                if outcome == compact::Outcome::Compacted && !self.temporary {
                    let idx = self.sync_session_index();
                    self.state.sessions[idx].messages = self.history.clone();
                    self.state.sessions[idx].touch(now_unix_secs());
                    save(self.profile.work.path(), &self.state)?;
                    self.profile.save_background()?;
                }
                return Ok(Flow::Next);
            }
            ("/permissions", _) => {
                self.screen.permissions_menu()?;
                self.flush_default_permission()?;
                return Ok(Flow::Next);
            }
            ("/tools", _) => {
                if self.screen.dialog_mode() == DialogMode::Chat {
                    self.screen.report(tr!("Инструменты", "Tools"), tr!(
                        "В режиме «Только чат» инструменты модели выключены. Режим меняется в /permissions.",
                        "Model tools are off in Chat only. Change the conversation mode in /permissions."
                    ))?;
                    return Ok(Flow::Next);
                }
                let resolved_provider = self
                    .resolve_effective(directory, self.screen.dialog_mode())
                    .ok()
                    .flatten()
                    .map(|resolved| resolved.provider);
                let mut tool_mode = resolved_provider.as_ref().map_or(
                    RequestMode {
                        diagnose: self.diagnose,
                        planning: self.planning,
                        desktop: cfg!(windows) && self.state.settings.desktop,
                        ..RequestMode::default()
                    },
                    |provider| {
                        self.state
                            .request_mode(provider, self.diagnose, self.planning)
                    },
                );
                tool_mode.creator = self.authoring;
                tool_mode.browser = self.browser_enabled;
                tool_mode.search = self.state.web.enabled();
                tool_mode.mcp = !self.hub.tools().is_empty();
                self.registry = extensions::Registry::load(
                    self.root,
                    directory,
                    &self.state.settings.extensions,
                );
                let mut sections = vec![format!(
                    "{}\n{}",
                    tr!("Основные инструменты", "Core tools"),
                    tools::names(tool_mode).join(" · ")
                )];
                let ext_tools = self.registry.tools(tool_mode);
                if !ext_tools.is_empty() {
                    let mut list = vec![tr!("Расширения", "Extensions").to_owned()];
                    for tool in ext_tools {
                        list.push(format!("• {} — {}", tool.name, tool.description));
                    }
                    sections.push(list.join("\n"));
                }
                if !self.planning && !self.diagnose && !self.recovery {
                    let tools = plugins::tool_summaries(&self.state.settings.plugins, directory)
                        .map(|(name, desc)| format!("• {name} — {desc}"))
                        .collect::<Vec<_>>();
                    if !tools.is_empty() {
                        sections.push(format!("OpenCode\n{}", tools.join("\n")));
                    }
                }
                for error in &self.registry.errors {
                    sections.push(format!("! {error}"));
                }
                if !self.planning {
                    let mut status = vec![tr!("Состояние модулей", "Module status").to_owned()];
                    status.push(if self.browser.is_some() {
                        tr!("• Браузер: запущен", "• Browser: running").into()
                    } else if self.browser_enabled {
                        tr!(
                            "• Браузер: готов (запустится по первому запросу)",
                            "• Browser: ready (starts on first use)"
                        )
                        .into()
                    } else {
                        tr!(
                            "• Браузер: выключен (/browser)",
                            "• Browser: disabled (/browser)"
                        )
                        .into()
                    });
                    status.push(if self.state.web.enabled() {
                        tr!(
                            "• Веб-поиск: включён (/search)",
                            "• Web search: enabled (/search)"
                        )
                        .into()
                    } else {
                        tr!(
                            "• Веб-поиск: выключен (/search)",
                            "• Web search: disabled (/search)"
                        )
                        .into()
                    });
                    status.push(if resolved_provider.as_ref().is_some_and(|p| p.vision) {
                        tr!("• Изображения: поддерживаются", "• Vision: enabled").into()
                    } else {
                        tr!(
                            "• Изображения: выключены (настройка в /model)",
                            "• Vision: disabled (configure in /model)"
                        )
                        .into()
                    });
                    let mcp_count = self.hub.tools().len();
                    status.push(trf!(
                        "• MCP-инструменты: {mcp_count} (/mcp)",
                        "• MCP tools: {mcp_count} (/mcp)"
                    ));
                    sections.push(status.join("\n"));
                }
                self.screen.report(
                    tr!("Доступные инструменты", "Available tools"),
                    &sections.join("\n\n"),
                )?;
                return Ok(Flow::Next);
            }
            ("/browser", _) => {
                let status = if self.browser.is_some() {
                    tr!("запущен", "running")
                } else if self.browser_enabled {
                    tr!("по запросу", "on demand")
                } else {
                    tr!("выключен", "disabled")
                };
                let options = [
                    format!(
                        "{} {}",
                        if self.browser.is_some() { "●" } else { "○" },
                        tr!("Запустить скрытый браузер", "Start hidden browser")
                    ),
                    format!(
                        "{} {}",
                        if self.browser.is_none() && self.browser_enabled {
                            "●"
                        } else {
                            "○"
                        },
                        tr!("Включить запуск по запросу", "Enable on-demand browser")
                    ),
                    format!(
                        "{} {}",
                        if !self.browser_enabled { "●" } else { "○" },
                        tr!("Отключить браузер", "Disable browser")
                    ),
                ];
                match self
                    .screen
                    .choose(&trf!("Браузер · {status}", "Browser · {status}"), &options)?
                {
                    Some(0) => {
                        self.browser_enabled = true;
                        if self.browser.is_none() {
                            self.screen
                                .busy(tr!("Запускаю браузер…", "Starting browser…"))?;
                            match browser::Browser::start() {
                                Ok(session) => {
                                    self.browser = Some(session);
                                    self.screen.notice(tr!("Браузер готов.", "Browser ready."));
                                }
                                Err(error) => {
                                    chat_error(&mut self.history, tr!("Браузер", "Browser"), error)
                                }
                            }
                        }
                    }
                    Some(1) => {
                        self.browser = None;
                        self.browser_enabled = true;
                        self.screen.notice(tr!(
                            "Браузер запустится при первом запросе.",
                            "Browser will start on first use."
                        ));
                    }
                    Some(2) => {
                        self.browser = None;
                        self.browser_enabled = false;
                        self.images.clear();
                        self.screen
                            .notice(tr!("Браузер выключен.", "Browser disabled."));
                    }
                    _ => {}
                }
                return Ok(Flow::Next);
            }
            ("/search", "") => {
                if search_menu(&mut self.screen, &mut self.state.web, &mut self.history)? {
                    save(self.profile.work.path(), &self.state)?;
                    self.profile.save_background()?;
                }
                return Ok(Flow::Next);
            }
            ("/search", query) => {
                show_web_search(&mut self.screen, &self.state.web, &mut self.history, query)?;
                return Ok(Flow::Next);
            }
            ("/project", _) => {
                let choices = vec![
                    "Web".into(),
                    "Python".into(),
                    "Rust".into(),
                    tr!("С нуля", "From scratch").into(),
                ];
                if let Some(starter) = self
                    .screen
                    .choose(tr!("Создать проект", "Create project"), &choices)?
                {
                    if starter == 3 {
                        self.screen.notice(tr!(
                            "Опиши проект в чате.",
                            "Describe the project in the chat."
                        ));
                    } else if self.diagnose {
                        self.screen
                            .notice(tr!("Переключись в /code.", "Switch to /code."));
                    } else {
                        match review_changes(
                            &mut self.screen,
                            permissions::Mode::Ask,
                            &Value::Null,
                            directory,
                            project::starter(starter),
                            &self.writes,
                            &mut self.baseline,
                            &mut self.batch_undo,
                            &mut self.undo_baseline,
                        ) {
                            Ok(message) => {
                                if let Some(undo) = self.batch_undo.clone() {
                                    self.notify_stale_tabs(&undo);
                                }
                                self.screen.notice(&message);
                            }
                            Err(error) => chat_error(
                                &mut self.history,
                                tr!("Создание проекта", "Create project"),
                                error,
                            ),
                        }
                    }
                }
                return Ok(Flow::Next);
            }
            ("/continue", _) if self.resume_turn => {}
            ("/continue", _) => {
                self.screen
                    .notice(tr!("Нет запроса для продолжения.", "No request to resume."));
                return Ok(Flow::Next);
            }
            ("/status", _) => {
                self.screen.status_panel(label, directory)?;
                return Ok(Flow::Next);
            }
            ("", _) => {}
            _ => {
                self.screen.notice(tr!(
                    "Неизвестная команда. /help — справка.",
                    "Unknown command. /help lists commands."
                ));
                return Ok(Flow::Next);
            }
        }

        Ok(Flow::Turn(implementation))
    }

    pub(super) fn apply_directory_change(&mut self, next: PathBuf) -> Result<()> {
        if next.starts_with(&self.bundle) {
            self.screen.notice(tr!(
                "Выбери папку вне профиля KarryCode.",
                "Choose a folder outside the KarryCode profile."
            ));
            return Ok(());
        }
        if next == self.directory {
            return Ok(());
        }
        if !self.temporary {
            let old_index = self.sync_session_index();
            let previous = self.state.sessions[old_index].clone();
            let recent = self.profile.recent.clone();
            self.profile.recent.remember(self.root, &next);
            self.index = move_session(&mut self.state.sessions, old_index, &self.bundle, &next);
            let mut moved_plan = self.plan.clone();
            moved_plan.recheck();
            self.state.sessions[self.index].plan = moved_plan;
            self.state.sessions[self.index].proposal = None;
            self.state.sessions[self.index].model = self.choice.clone();
            self.state.sessions[self.index].efforts = self.efforts.clone();
            self.state.sessions[self.index].results.clear();
            self.state.sessions[self.index].touch(now_unix_secs());
            if let Err(error) =
                save(self.profile.work.path(), &self.state).and_then(|()| self.profile.save())
            {
                self.state.sessions.pop();
                self.state.sessions.insert(old_index, previous);
                self.index = old_index;
                self.profile.recent = recent;
                save(self.profile.work.path(), &self.state)?;
                self.screen.notice(&format!("{error:#}"));
                return Ok(());
            }
            *self.workspace = next.clone();
        }
        #[cfg(windows)]
        {
            self.desktop_access.reset_chat();
            self.desktop = None;
            self.desktop_owner = None;
            self.screen.desktop_active(false);
        }
        self.plugins = Default::default();
        self.directory = next;
        self.plan.recheck();
        self.results = project_tools::Results::default();
        self.last_check = None;
        self.skills = skills::discover(&self.directory, self.root);
        self.registry =
            extensions::Registry::load(self.root, &self.directory, &self.state.settings.extensions);
        self.registry.skills(&mut self.skills);
        if !self.safe_ui {
            self.packs = self.registry.appearances();
            restore_appearance(&mut self.screen, &self.packs, &self.state.settings)?;
        }
        self.hub = mcp::Hub::load(&self.directory);
        self.prune_workspace_pool();
        self.preview = None;
        self.proposed_plan = None;
        self.batch_undo = None;
        self.undo_baseline = None;
        self.baseline.clear();
        self.screen.clear_change_log();
        self.resume_turn = false;
        self.images.clear();
        let restored_queue = self.screen.return_queued_to_draft();
        self.history.push(Message {
            role: "event".into(),
            content: trf!(
                "Папка проекта · {}",
                "Project folder · {}",
                crate::folders::display(&self.directory)
            ),
            ..Default::default()
        });
        if restored_queue {
            self.screen.notice(tr!(
                "Папка проекта изменена. Очередь возвращена в черновик.",
                "Project folder changed. Queued message returned to draft."
            ));
        } else {
            self.screen
                .notice(tr!("Папка проекта изменена.", "Project folder changed."));
        }
        Ok(())
    }

    fn session_display_title(session: &Session) -> String {
        if let Some(title) = session.title.as_deref().and_then(tabs::sanitize_ai_title) {
            return title;
        }
        session
            .messages
            .iter()
            .find(|msg| msg.role == "user" && !msg.summary)
            .and_then(|msg| msg.content.lines().next())
            .unwrap_or(tr!("Новый чат", "New chat"))
            .chars()
            .filter(|ch| !ch.is_control())
            .take(56)
            .collect()
    }

    fn session_list_row(
        &self,
        session: &Session,
        include_mark: bool,
        ts: Option<u64>,
    ) -> (String, String) {
        let name = Self::session_display_title(session);
        let turns = session
            .messages
            .iter()
            .filter(|msg| msg.role == "user" && !msg.summary)
            .count();
        let count_tag = if turns > 0 {
            trf!("  ·  {turns} сообщ.", "  ·  {turns} msgs")
        } else {
            String::new()
        };
        let date_col = ts
            .map(format_session_time)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| tr!("без даты", "no date").to_owned());
        let left = if include_mark {
            let sid = tabs::session_id(session);
            let mark = if sid == Some(self.session_id) && !self.temporary {
                "●"
            } else if sid.is_some_and(|id| self.tabs.order().contains(&id)) {
                "◌"
            } else {
                " "
            };
            format!("{mark} {name}{count_tag}")
        } else {
            format!("  {name}{count_tag}")
        };
        (left, date_col)
    }

    fn build_sessions_drawer_state(
        &self,
        directory: &Path,
        preserve_selected: Option<usize>,
        show_all_projects: bool,
    ) -> ui::DrawerState {
        let (project, portable) = project_location(&self.bundle, directory);
        let mut other_projects_count = 0usize;
        let mut candidates: Vec<(usize, u64, ui::SessionEntry)> = Vec::new();
        for (i, session) in self.state.sessions.iter().enumerate() {
            if session.archived {
                continue;
            }
            let same_project = session.project == project && session.portable == portable;
            if !same_project {
                other_projects_count += 1;
                if !show_all_projects {
                    continue;
                }
            }
            let ts = session.last_timestamp();
            let sid = tabs::session_id(session).unwrap_or(0);
            let title = Self::session_display_title(session);
            let project_label = (!same_project)
                .then(|| session_project_label(&self.bundle, session))
                .flatten();
            let msg_count = session
                .messages
                .iter()
                .filter(|msg| msg.role == "user" && !msg.summary)
                .count();
            let date_col = ts.map(format_session_time).unwrap_or_default();
            let is_active = sid == self.session_id && !self.temporary;
            let is_open_tab = self.tabs.order().contains(&sid);
            let is_busy = self.bg_turns.contains_key(&sid) || self.tabs.is_busy(sid);
            candidates.push((
                i,
                ts.unwrap_or(0),
                ui::SessionEntry {
                    session_index: i,
                    session_id: sid,
                    title,
                    project_label,
                    date_col,
                    msg_count,
                    is_active,
                    is_open_tab,
                    is_busy,
                },
            ));
        }
        candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
        let entries: Vec<ui::SessionEntry> =
            candidates.into_iter().map(|(_, _, entry)| entry).collect();
        let archived_count = self
            .state
            .sessions
            .iter()
            .filter(|session| {
                session.archived
                    && (show_all_projects
                        || (session.project == project && session.portable == portable))
            })
            .count();
        let default_sel = entries.iter().position(|e| e.is_active).unwrap_or(0);
        let mut state = ui::DrawerState {
            entries,
            selected: preserve_selected.unwrap_or(default_sel),
            scroll: 0,
            pending_delete: None,
            archived_count,
            show_all_projects,
            other_projects_count,
        };
        state.clamp();
        state
    }

    fn sessions_menu(&mut self, _directory: &Path, label: &str) -> Result<()> {
        if !self.temporary {
            let idx = self.sync_session_index();
            if self.state.sessions[idx].messages.is_empty()
                && self.state.sessions[idx].last_timestamp().is_none()
            {
                self.state.sessions[idx].touch(now_unix_secs());
            }
        }
        let mut show_all_projects = false;
        let cur_dir = self.directory.clone();
        let initial = self.build_sessions_drawer_state(&cur_dir, None, show_all_projects);
        if initial.total_rows() == 0
            && initial.other_projects_count == 0
            && self.screen.is_headless()
        {
            self.screen.notice(tr!(
                "В этом проекте пока нет сохранённых диалогов.",
                "No saved conversations in this project yet."
            ));
            return Ok(());
        }
        let mut current_entries = initial.entries.clone();
        self.screen
            .open_sessions_drawer(&self.history, label, &cur_dir, initial)?;
        loop {
            let cur_dir = self.directory.clone();
            match self
                .screen
                .poll_sessions_drawer(&self.history, label, &cur_dir)?
            {
                ui::DrawerAction::Tick => {
                    let _ = self.poll_background_turns()?;
                    self.sync_tab_bar();
                    let cur_dir = self.directory.clone();
                    let refreshed =
                        self.build_sessions_drawer_state(&cur_dir, None, show_all_projects);
                    current_entries = refreshed.entries.clone();
                    self.screen.refresh_sessions_entries(
                        refreshed.entries,
                        refreshed.archived_count,
                        refreshed.other_projects_count,
                    );
                }
                ui::DrawerAction::ToggleScope => {
                    show_all_projects = !show_all_projects;
                    let cur_dir = self.directory.clone();
                    let next = self.build_sessions_drawer_state(&cur_dir, None, show_all_projects);
                    current_entries = next.entries.clone();
                    self.screen.update_sessions_drawer(next);
                }
                ui::DrawerAction::Close => {
                    self.screen
                        .close_sessions_drawer(&self.history, label, &cur_dir)?;
                    break;
                }
                ui::DrawerAction::Open(row_idx) => {
                    let target = current_entries.get(row_idx).map(|e| e.session_index);
                    self.screen.close_sessions_drawer_instant();
                    if let Some(session_index) = target
                        && session_index < self.state.sessions.len()
                    {
                        self.open_session_tab(session_index)?;
                    }
                    break;
                }
                ui::DrawerAction::Delete(row_idx) => {
                    if let Some(entry) = current_entries.get(row_idx) {
                        let _ = self.delete_session(entry.session_index, &cur_dir)?;
                        let fresh_dir = self.directory.clone();
                        let next = self.build_sessions_drawer_state(
                            &fresh_dir,
                            Some(row_idx),
                            show_all_projects,
                        );
                        current_entries = next.entries.clone();
                        self.screen.update_sessions_drawer(next);
                    }
                }
                ui::DrawerAction::OpenArchive => {
                    self.screen
                        .close_sessions_drawer(&self.history, label, &cur_dir)?;
                    self.archive_menu(&cur_dir, label)?;
                    break;
                }
                ui::DrawerAction::NewSession => {
                    self.screen.close_sessions_drawer_instant();
                    let cur_dir = self.directory.clone();
                    let (project, portable) = project_location(&self.bundle, &cur_dir);
                    let id = tabs::fresh_id()?;
                    let now = now_unix_secs();
                    self.stash_active_tab();
                    self.state.sessions.push(Session {
                        id: Some(tabs::format_id(id)),
                        project,
                        portable,
                        messages: vec![],
                        mode: DialogMode::Agent,
                        created_at: (now > 0).then_some(now),
                        updated_at: (now > 0).then_some(now),
                        ..Default::default()
                    });
                    self.tabs.open(id);
                    let st = tabs::TabState::fresh(id, cur_dir, false)
                        .with_permission_mode(self.state.settings.default_permission_mode);
                    self.tab_states.insert(id, st);
                    self.activate_tab_state(id)?;
                    self.sync_tab_bar();
                    save(self.profile.work.path(), &self.state)?;
                    self.profile.save_background()?;
                    break;
                }
            }
        }
        Ok(())
    }

    pub(super) fn sessions_menu_live(
        &mut self,
        _directory: &Path,
        label: &str,
    ) -> Result<LiveSessionOutcome> {
        if !self.temporary {
            let idx = self.sync_session_index();
            if self.state.sessions[idx].messages.is_empty()
                && self.state.sessions[idx].last_timestamp().is_none()
            {
                self.state.sessions[idx].touch(now_unix_secs());
            }
        }
        let mut show_all_projects = false;
        let cur_dir = self.directory.clone();
        let initial = self.build_sessions_drawer_state(&cur_dir, None, show_all_projects);
        if initial.total_rows() == 0
            && initial.other_projects_count == 0
            && self.screen.is_headless()
        {
            self.screen.notice(tr!(
                "В этом проекте пока нет сохранённых диалогов.",
                "No saved conversations in this project yet."
            ));
            return Ok(LiveSessionOutcome::Stay);
        }
        let mut current_entries = initial.entries.clone();
        self.screen
            .open_sessions_drawer(&self.history, label, &cur_dir, initial)?;
        loop {
            let cur_dir = self.directory.clone();
            match self
                .screen
                .poll_sessions_drawer(&self.history, label, &cur_dir)?
            {
                ui::DrawerAction::Tick => {
                    let _ = self.poll_background_turns()?;
                    self.sync_tab_bar();
                    let cur_dir = self.directory.clone();
                    let refreshed =
                        self.build_sessions_drawer_state(&cur_dir, None, show_all_projects);
                    current_entries = refreshed.entries.clone();
                    self.screen.refresh_sessions_entries(
                        refreshed.entries,
                        refreshed.archived_count,
                        refreshed.other_projects_count,
                    );
                }
                ui::DrawerAction::ToggleScope => {
                    show_all_projects = !show_all_projects;
                    let cur_dir = self.directory.clone();
                    let next = self.build_sessions_drawer_state(&cur_dir, None, show_all_projects);
                    current_entries = next.entries.clone();
                    self.screen.update_sessions_drawer(next);
                }
                ui::DrawerAction::Close => {
                    self.screen
                        .close_sessions_drawer(&self.history, label, &cur_dir)?;
                    return Ok(LiveSessionOutcome::Stay);
                }
                ui::DrawerAction::Open(row_idx) => {
                    let target = current_entries
                        .get(row_idx)
                        .map(|e| (e.session_index, e.session_id));
                    if let Some((session_index, sid)) = target
                        && sid != self.session_id
                        && session_index < self.state.sessions.len()
                    {
                        self.screen.close_sessions_drawer_instant();
                        return Ok(LiveSessionOutcome::OpenSession(session_index));
                    }
                    self.screen
                        .close_sessions_drawer(&self.history, label, &cur_dir)?;
                    return Ok(LiveSessionOutcome::Stay);
                }
                ui::DrawerAction::Delete(row_idx) => {
                    if let Some(entry) = current_entries.get(row_idx).cloned() {
                        if entry.session_id == self.session_id {
                            if self.screen.confirm_close_busy_tab()? {
                                self.screen.close_sessions_drawer(
                                    &self.history,
                                    label,
                                    &cur_dir,
                                )?;
                                return Ok(LiveSessionOutcome::DeleteActive(entry.session_index));
                            }
                        } else {
                            let _ = self.delete_session(entry.session_index, &cur_dir)?;
                            let fresh_dir = self.directory.clone();
                            let next = self.build_sessions_drawer_state(
                                &fresh_dir,
                                Some(row_idx),
                                show_all_projects,
                            );
                            current_entries = next.entries.clone();
                            self.screen.update_sessions_drawer(next);
                        }
                    }
                }
                ui::DrawerAction::OpenArchive => {
                    self.screen
                        .close_sessions_drawer(&self.history, label, &cur_dir)?;
                    return Ok(LiveSessionOutcome::OpenArchive);
                }
                ui::DrawerAction::NewSession => {
                    self.screen.close_sessions_drawer_instant();
                    return Ok(LiveSessionOutcome::NewSession);
                }
            }
        }
    }

    fn archive_menu(&mut self, _directory: &Path, label: &str) -> Result<()> {
        let mut show_all_projects = false;
        loop {
            let cur_dir = self.directory.clone();
            let (project, portable) = project_location(&self.bundle, &cur_dir);
            let mut other_archived = 0usize;
            let mut archived: Vec<(usize, u64, (String, String))> = Vec::new();
            for (i, session) in self.state.sessions.iter().enumerate() {
                if !session.archived {
                    continue;
                }
                let same_project = session.project == project && session.portable == portable;
                if !same_project {
                    other_archived += 1;
                    if !show_all_projects {
                        continue;
                    }
                }
                let ts = session.last_timestamp().or(session.archived_at);
                let sort_key = session.archived_at.or(ts).unwrap_or(0);
                let (mut left, date_col) = self.session_list_row(session, false, ts);
                if !same_project && let Some(folder) = session_project_label(&self.bundle, session)
                {
                    left.push_str(&format!("  [{folder}]"));
                }
                archived.push((i, sort_key, (left, date_col)));
            }
            archived.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));

            let mut rows = vec![(
                tr!("+ Архивировать текущий чат", "+ Archive current chat").to_owned(),
                String::new(),
            )];
            let has_scope_row = other_archived > 0 || show_all_projects;
            if has_scope_row {
                if show_all_projects {
                    rows.push((
                        tr!("⇄ Только текущая папка", "⇄ Current folder only").to_owned(),
                        tr!("фильтр", "filter").to_owned(),
                    ));
                } else {
                    rows.push((
                        trf!(
                            "⇄ Показать все проекты (+{other_archived})",
                            "⇄ Show all projects (+{other_archived})"
                        ),
                        tr!("фильтр", "filter").to_owned(),
                    ));
                }
            }
            rows.extend(archived.iter().map(|(_, _, row)| row.clone()));

            let title = if archived.is_empty() {
                tr!("Архив чатов", "Archived chats").to_owned()
            } else {
                trf!("Архив чатов ({})", "Archived chats ({})", archived.len())
            };
            let Some(choice) = self.screen.choose_columns(&title, &rows)? else {
                return Ok(());
            };
            if choice == 0 {
                if self.temporary || self.recovery {
                    self.screen.notice(tr!(
                        "Временный чат не сохраняется и не может быть архивирован.",
                        "Temporary chat is not saved and cannot be archived."
                    ));
                    return Ok(());
                }
                if self.history.is_empty() {
                    self.screen.notice(tr!(
                        "Текущий чат пуст — архивировать нечего.",
                        "Current chat is empty — nothing to archive."
                    ));
                    return Ok(());
                }
                let old_sid = self.session_id;
                let is_busy = self.bg_turns.contains_key(&old_sid) || self.tabs.is_busy(old_sid);
                if is_busy && !self.screen.confirm_close_busy_tab()? {
                    continue;
                }
                if let Some(bg) = self.bg_turns.remove(&old_sid) {
                    bg.canceled.store(true, Ordering::Relaxed);
                }
                self.pending_titles.remove(&old_sid);

                let now = now_unix_secs();
                let idx = self.sync_session_index();
                self.state.sessions[idx].title = self.title.clone();
                self.state.sessions[idx].messages = self.history.clone();
                self.state.sessions[idx].mode = self.screen.dialog_mode();
                self.state.sessions[idx].plan = self.plan.clone();
                self.state.sessions[idx].model = self.choice.clone();
                self.state.sessions[idx].efforts = self.efforts.clone();
                self.state.sessions[idx].proposal = self.proposed_plan.clone();
                self.state.sessions[idx].results = self.results.to_persisted();
                self.state.sessions[idx].archived = true;
                self.state.sessions[idx].archived_at = (now > 0).then_some(now);
                self.state.sessions[idx].touch(now);

                self.tabs.forget(old_sid);
                self.tab_states.remove(&old_sid);
                self.runtime.clear_session(old_sid);
                self.preview = None;
                #[cfg(windows)]
                {
                    self.desktop_access.end_turn();
                    self.desktop = None;
                    if self.desktop_owner == Some(old_sid) {
                        self.desktop_owner = None;
                    }
                    self.screen.desktop_active(false);
                }

                if let Some(next_id) = self.tabs.active() {
                    self.activate_tab_state(next_id)?;
                } else {
                    let fresh_id = tabs::fresh_id()?;
                    self.state.sessions.push(Session {
                        id: Some(tabs::format_id(fresh_id)),
                        project,
                        portable,
                        messages: vec![],
                        mode: DialogMode::Agent,
                        created_at: (now > 0).then_some(now),
                        updated_at: (now > 0).then_some(now),
                        ..Default::default()
                    });
                    self.tabs.open(fresh_id);
                    let st = tabs::TabState::fresh(fresh_id, cur_dir, false)
                        .with_permission_mode(self.state.settings.default_permission_mode);
                    self.tab_states.insert(fresh_id, st);
                    self.activate_tab_state(fresh_id)?;
                }
                self.sync_tab_bar();
                self.prune_workspace_pool();
                let active_dir = self.directory.clone();
                self.screen
                    .tool_background(&self.history, label, &active_dir)?;
                save(self.profile.work.path(), &self.state)?;
                self.profile.save_background()?;
                self.screen.notice(tr!(
                    "Чат перенесён в архив. Вернуть его можно в /archive.",
                    "Chat archived. Restore it anytime in /archive."
                ));
                return Ok(());
            }
            if has_scope_row && choice == 1 {
                show_all_projects = !show_all_projects;
                continue;
            }
            let item_offset = 1 + usize::from(has_scope_row);
            let session_idx = archived[choice - item_offset].0;
            let item_title = Self::session_display_title(&self.state.sessions[session_idx]);
            let actions = [
                tr!("Разархивировать и открыть", "Unarchive and open").to_owned(),
                tr!("Только разархивировать", "Unarchive only").to_owned(),
            ];
            let Some(action) = self.screen.choose(&item_title, &actions)? else {
                continue;
            };
            let now = now_unix_secs();
            self.state.sessions[session_idx].archived = false;
            self.state.sessions[session_idx].archived_at = None;
            self.state.sessions[session_idx].touch(now);
            save(self.profile.work.path(), &self.state)?;
            self.profile.save_background()?;
            if action == 0 {
                self.open_session_tab(session_idx)?;
                self.sync_tab_bar();
                self.screen.notice(tr!(
                    "Чат возвращён из архива.",
                    "Chat restored from archive."
                ));
                return Ok(());
            }
            self.screen.notice(tr!(
                "Чат возвращён из архива и доступен в /sessions.",
                "Chat restored from archive and available in /sessions."
            ));
        }
    }

    fn update_menu(&mut self) -> Result<()> {
        let Some(check_result) = self.screen.wait_for_web(
            tr!(
                "Проверяю обновления KarryCode…",
                "Checking for KarryCode updates…"
            ),
            update::check_now,
        )?
        else {
            self.screen.notice(tr!(
                "Проверка обновлений отменена.",
                "Update check canceled."
            ));
            return Ok(());
        };
        let plan = match check_result {
            Ok(plan) => plan,
            Err(error) => {
                self.screen.report(
                    tr!("Обновление KarryCode", "KarryCode Update"),
                    &format!("{error:#}"),
                )?;
                return Ok(());
            }
        };

        let available_ver = plan.recommended.as_ref().map(|rel| rel.version.clone());
        self.screen.set_available_update(available_ver.clone());
        update::write_cache(self.profile.work.path(), available_ver);

        let chosen = match (plan.recommended, plan.latest_prerelease) {
            (None, None) => {
                let channel = if update::ReleaseVersion::parse(crate::RELEASE_VERSION)
                    .is_some_and(|v| v.is_prerelease())
                {
                    "pre-release"
                } else {
                    "stable"
                };
                let body = trf!(
                    "Текущая версия: KarryCode CLI {} ({channel})\n\nУстановлена актуальная версия, обновлений нет.",
                    "Current version: KarryCode CLI {} ({channel})\n\nYou are up to date; no newer releases found.",
                    crate::RELEASE_VERSION
                );
                self.screen
                    .report(tr!("Обновление KarryCode", "KarryCode Update"), &body)?;
                return Ok(());
            }
            (Some(rec), None) => rec,
            (None, Some(pre)) => pre,
            (Some(rec), Some(pre)) => {
                let options = [
                    trf!(
                        "{} · стабильный релиз (рекомендуется)",
                        "{} · stable release (recommended)",
                        rec.version
                    ),
                    trf!(
                        "{} · предварительная сборка (pre-release)",
                        "{} · pre-release build",
                        pre.version
                    ),
                ];
                match self.screen.choose(
                    tr!("Выбери версию для обновления", "Choose update release"),
                    &options,
                )? {
                    Some(0) => rec,
                    Some(1) => pre,
                    _ => return Ok(()),
                }
            }
        };

        let kind = if chosen.prerelease {
            tr!("предварительная сборка (pre-release)", "pre-release build")
        } else {
            tr!("стабильный релиз", "stable release")
        };
        let notes = update::format_release_notes(&chosen.body);
        let mut detail = trf!(
            "Текущая версия: {}\nНовая версия: {} ({kind})\nРепозиторий: {}\nФайл: {}\n\nПеред заменой проверяется SHA-256 из {} и вывод --version.",
            "Current version: {}\nNew version: {} ({kind})\nRepository: {}\nAsset: {}\n\nSHA-256 from {} and --version output are verified before replacing the binary.",
            crate::RELEASE_VERSION,
            chosen.version,
            update::REPO,
            chosen.asset_name,
            chosen.sums_name
        );
        if !notes.is_empty() {
            detail.push_str("\n\n");
            detail.push_str(&notes);
        }
        let title = trf!(
            "Установить KarryCode {}?",
            "Install KarryCode {}?",
            chosen.version
        );
        if !self.screen.review(&title, &detail)? {
            return Ok(());
        }

        let confirm_title = trf!(
            "Точно обновить KarryCode до {}?",
            "Confirm updating KarryCode to {}?",
            chosen.version
        );
        let confirm_options = [
            tr!("Отмена", "Cancel").to_owned(),
            trf!(
                "Да, скачать и установить {}",
                "Yes, download and install {}",
                chosen.version
            ),
        ];
        if self.screen.choose(&confirm_title, &confirm_options)? != Some(1) {
            self.screen
                .notice(tr!("Обновление отменено.", "Update canceled."));
            return Ok(());
        }

        let target_version = chosen.version.clone();
        let label = trf!(
            "Скачиваю KarryCode {}…",
            "Downloading KarryCode {}…",
            target_version
        );
        let Some(install_result) = self.screen.wait_for_web_with_timeout(
            &label,
            update::DOWNLOAD_TIMEOUT,
            move |cancel| update::install_release(&chosen, cancel),
        )?
        else {
            self.screen.notice(tr!(
                "Установка обновления отменена.",
                "Update installation canceled."
            ));
            return Ok(());
        };
        match install_result {
            Ok(installed) => {
                self.screen.set_available_update(None);
                update::write_cache(self.profile.work.path(), None);
                let report = trf!(
                    "Установлена версия KarryCode CLI {installed}.\n\nПерезапусти karrycode, чтобы перейти на новую версию.",
                    "Installed KarryCode CLI {installed}.\n\nRestart karrycode to run the new version."
                );
                self.screen
                    .report(tr!("Обновление установлено", "Update installed"), &report)?;
                self.screen.notice(&trf!(
                    "Обновление {installed} установлено — перезапусти karrycode.",
                    "Update {installed} installed — restart karrycode."
                ));
            }
            Err(error) => {
                self.screen.report(
                    tr!("Ошибка обновления", "Update failed"),
                    &format!("{error:#}"),
                )?;
            }
        }
        Ok(())
    }
}
pub(super) fn edit_agent_settings(
    screen: &mut ui::Screen,
    state: &mut State,
    history: &mut Vec<Message>,
    command: &str,
    files: &mut model_config::ModelFiles,
    choice: &mut Option<model_config::Choice>,
) -> Result<bool> {
    let before = model_config::Snapshot::capture(state);
    let old_choice = choice.clone();
    let edited = if matches!(command, "/provider" | "/providers") {
        models::provider_menu(screen, state)
    } else {
        models::model_menu(screen, state, history, choice)
    };
    let changed = match edited {
        Ok(changed) => changed,
        Err(error) => {
            before.restore(state);
            *choice = old_choice;
            chat_error(
                history,
                tr!("Настройки модели", "Model settings"),
                format_args!("{error:#}"),
            );
            return Ok(false);
        }
    };
    if changed && let Err(error) = files.write(state) {
        before.restore(state);
        *choice = old_choice;
        screen.notice("");
        chat_error(history, tr!("Конфиг моделей", "Model configuration"), error);
        return Ok(false);
    }
    Ok(changed)
}

#[cfg(test)]
pub(super) fn slash_command(text: &str) -> bool {
    !text.contains('\n') && text.trim_start().starts_with('/')
}

pub(super) fn choose_reasoning(
    screen: &mut ui::Screen,
    resolved: &effort::Resolved,
    allow_edit: bool,
) -> Result<Option<ui::ReasoningPick>> {
    screen.reasoning(resolved.provider.reasoning, &resolved.allowed, allow_edit)
}

pub(super) fn set_session_reasoning(
    resolved: &effort::Resolved,
    efforts: &mut effort::Efforts,
    level: Reasoning,
) -> Result<()> {
    ensure!(
        resolved.allowed.contains(&level),
        "{}",
        tr!(
            "Этот уровень не включён для модели. Настрой его через /model → F3.",
            "This level is not enabled for the model. Configure it in /model → F3."
        )
    );
    let mut provider = resolved.provider.clone();
    provider.reasoning = level;
    apply_reasoning(&provider, &mut json!({}))?;
    efforts.set(provider.connection.id, &provider.model, level);
    Ok(())
}

pub(super) fn edit_available_reasoning(
    screen: &mut ui::Screen,
    state: &mut State,
    files: &mut model_config::ModelFiles,
    history: &mut Vec<Message>,
    resolved: &effort::Resolved,
) -> Result<bool> {
    let before = model_config::Snapshot::capture(state);
    let saved = state
        .models
        .get(resolved.saved_index)
        .context(tr!("Модель не найдена", "Model not found"))?;
    let connection = state
        .connection(saved.connection)
        .context(tr!("Провайдер модели не найден", "Missing model provider"))?
        .clone();
    let mut draft = saved.settings.clone();
    if !screen.edit_reasoning_levels_direct(&mut draft, &connection)? {
        return Ok(false);
    }
    state.models[resolved.saved_index].settings = draft;
    if let Err(error) = files.write(state) {
        before.restore(state);
        screen.notice("");
        chat_error(history, tr!("Конфиг моделей", "Model configuration"), error);
        return Ok(false);
    }
    Ok(true)
}

pub(super) fn init_document(directory: &Path) -> Result<Option<(PathBuf, String)>> {
    let target = directory.join("AGENTS.md");
    if target.exists() {
        return Ok(None);
    }
    let name = directory
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".into());
    let mut stacks: Vec<&str> = Vec::new();
    let mut commands: Vec<String> = Vec::new();
    if directory.join("Cargo.toml").is_file() {
        stacks.push("Rust / Cargo");
        commands.push("cargo fmt --all --check".into());
        commands.push("cargo clippy --locked --workspace --all-targets -- -D warnings".into());
        commands.push("cargo test --locked --workspace".into());
    }
    if let Ok(text) = fs::read_to_string(directory.join("package.json"))
        && let Ok(value) = serde_json::from_str::<Value>(&text)
    {
        stacks.push("Node.js");
        let before = commands.len();
        let scripts = value.get("scripts").and_then(Value::as_object);
        for key in ["test", "build", "lint", "check"] {
            if scripts.is_some_and(|scripts| scripts.contains_key(key)) {
                commands.push(format!("npm run {key}"));
            }
        }
        if commands.len() == before {
            commands.push("npm test".into());
        }
    }
    if ["pyproject.toml", "requirements.txt", "setup.py"]
        .iter()
        .any(|file| directory.join(file).exists())
    {
        stacks.push("Python");
        commands.push("python -m pytest".into());
    }
    if directory.join("go.mod").exists() {
        stacks.push("Go");
        commands.push("go test ./...".into());
    }
    let mut entries = Vec::new();
    if let Ok(read) = fs::read_dir(directory) {
        for entry in read.filter_map(Result::ok).take(40) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.')
                || matches!(
                    name.as_str(),
                    "target" | "node_modules" | "dist" | "profile" | "vendor"
                )
            {
                continue;
            }
            let suffix = if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                "/"
            } else {
                ""
            };
            entries.push(format!("`{name}{suffix}`"));
            if entries.len() >= 24 {
                break;
            }
        }
    }
    let stack = if stacks.is_empty() {
        "not detected".to_owned()
    } else {
        stacks.join(", ")
    };
    let commands = if commands.is_empty() {
        "No checks detected. Look for build and test commands in project documentation and CI."
            .to_owned()
    } else {
        commands
            .iter()
            .map(|command| format!("- `{command}`"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let structure = if entries.is_empty() {
        "empty".to_owned()
    } else {
        entries.join(" · ")
    };
    let content = format!(
        "# AGENTS.md\n\n\
         Project guidance for coding agents, generated by KarryCode `/init`.\n\n\
         ## Project\n\n\
         - Name: `{name}`\n\
         - Stack: {stack}\n\n\
         ## Suggested checks\n\n\
         {commands}\n\n\
         ## Project layout\n\n\
         {structure}\n\n\
         ## Working guidelines\n\n\
         - Read the README, applicable project instructions and relevant tests before editing.\n\
         - Check the current diff. Preserve unrelated work and match local conventions.\n\
         - Read each target file before editing. If it changed, recheck the affected lines.\n\
         - Verify the detected commands against the current project. Run relevant checks within the allowed permissions.\n\
         - Keep credentials, private profile data and `.env` contents out of output and commits.\n\
         - Report observed results, unresolved failures and any checks you could not run.\n"
    );
    Ok(Some((target, content)))
}

pub(super) fn project_location(bundle: &Path, directory: &Path) -> (String, bool) {
    match directory.strip_prefix(bundle) {
        Ok(relative) => (relative.to_string_lossy().replace('\\', "/"), true),
        Err(_) => (directory.to_string_lossy().into_owned(), false),
    }
}

/// Resolves a saved `Session.(project, portable)` back to its canonical directory on disk.
/// Returns `None` when the path is empty, invalid, escapes `bundle` (for portable paths),
/// or no longer exists as a directory.
pub(super) fn resolve_session_directory(bundle: &Path, session: &Session) -> Option<PathBuf> {
    if session.portable {
        let root = bundle.canonicalize().ok()?;
        let relative = Path::new(&session.project);
        if !relative.as_os_str().is_empty() && !crate::identity::valid(relative) {
            return None;
        }
        let path = root.join(relative).canonicalize().ok()?;
        (path.starts_with(&root) && path.is_dir()).then_some(path)
    } else {
        if session.project.is_empty() {
            return None;
        }
        let path = Path::new(&session.project);
        if !path.is_absolute() {
            return None;
        }
        let canonical = path.canonicalize().ok()?;
        canonical.is_dir().then_some(canonical)
    }
}

/// Returns a short display folder name for a session belonging to another project.
pub(super) fn session_project_label(bundle: &Path, session: &Session) -> Option<String> {
    if let Some(dir) = resolve_session_directory(bundle, session) {
        return dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| Some(crate::folders::display(&dir)));
    }
    if session.project.is_empty() {
        return None;
    }
    Path::new(&session.project)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| Some(session.project.clone()))
}

pub(super) fn move_session(
    sessions: &mut Vec<Session>,
    index: usize,
    bundle: &Path,
    directory: &Path,
) -> usize {
    let mut session = sessions.remove(index);
    (session.project, session.portable) = project_location(bundle, directory);
    sessions.push(session);
    sessions.len() - 1
}

pub(super) enum LiveSessionOutcome {
    Stay,
    OpenSession(usize),
    NewSession,
    OpenArchive,
    DeleteActive(usize),
}

pub(super) fn no_model_label(state: &State) -> &'static str {
    if state.connections.is_empty() {
        tr!(
            "Добавь провайдера в /provider",
            "Add a provider in /provider"
        )
    } else {
        tr!("Модель не выбрана · /model", "No model selected · /model")
    }
}

pub(super) fn live_reasoning(
    screen: &mut ui::Screen,
    resolved: &effort::Resolved,
    efforts: &mut effort::Efforts,
    level: Reasoning,
) -> bool {
    match set_session_reasoning(resolved, efforts, level) {
        Ok(()) => {
            screen.set_reasoning(level);
            screen.notice(tr!(
                "Рассуждение применится к следующему запросу.",
                "Reasoning applies to the next request."
            ));
            true
        }
        Err(error) => {
            screen.notice(&error.to_string());
            false
        }
    }
}

pub(super) fn search_menu(
    screen: &mut ui::Screen,
    settings: &mut web::Settings,
    history: &mut Vec<Message>,
) -> Result<bool> {
    let active = settings.active_provider();
    let search_right = match &active {
        web::ActiveProvider::Disabled => {
            tr!("○ выключен · выбери ниже", "○ off · pick below").into()
        }
        web::ActiveProvider::Mwmbl => "Mwmbl".into(),
        web::ActiveProvider::Searx { local: true, .. } => "SearXNG · 127.0.0.1:8080".into(),
        web::ActiveProvider::Searx { local: false, url } => url.clone(),
        web::ActiveProvider::Brave => "Brave Search".into(),
        web::ActiveProvider::Exa => "Exa".into(),
        web::ActiveProvider::Tavily => "Tavily".into(),
        web::ActiveProvider::Keenable { has_key: true } => {
            tr!("Keenable (ключ)", "Keenable (key)").into()
        }
        web::ActiveProvider::Keenable { has_key: false } => {
            tr!("Keenable (без ключа)", "Keenable (keyless)").into()
        }
    };
    let is_mwmbl = matches!(active, web::ActiveProvider::Mwmbl);
    let is_local_searx = matches!(active, web::ActiveProvider::Searx { local: true, .. });
    let custom_searx_url = match &active {
        web::ActiveProvider::Searx { local: false, url } => Some(url.clone()),
        _ => None,
    };
    let is_brave = matches!(active, web::ActiveProvider::Brave);
    let is_exa = matches!(active, web::ActiveProvider::Exa);
    let is_tavily = matches!(active, web::ActiveProvider::Tavily);
    let keenable_state = match active {
        web::ActiveProvider::Keenable { has_key } => Some(has_key),
        _ => None,
    };
    let is_disabled = matches!(active, web::ActiveProvider::Disabled);

    let rows: Vec<(String, String)> = vec![
        (
            tr!("Найти в интернете", "Search the web").into(),
            search_right,
        ),
        (
            tr!("Встроенный поиск · Mwmbl", "Built-in search · Mwmbl").into(),
            if is_mwmbl {
                tr!("● активен · без ключа", "● active · keyless").into()
            } else {
                tr!("без ключа", "keyless").into()
            },
        ),
        (
            tr!("Локальный SearXNG", "Local SearXNG").into(),
            if is_local_searx {
                tr!("● активен · 127.0.0.1:8080", "● active · 127.0.0.1:8080").into()
            } else {
                "127.0.0.1:8080".into()
            },
        ),
        (
            tr!("Другой URL SearXNG", "Custom SearXNG URL").into(),
            match custom_searx_url {
                Some(url) => trf!("● активен · {url}", "● active · {url}"),
                None => tr!("свой сервер", "custom server").into(),
            },
        ),
        (
            "Brave Search".into(),
            if is_brave {
                tr!("● активен · с ключом", "● active · API key").into()
            } else {
                tr!("API-ключ", "API key").into()
            },
        ),
        (
            "Exa".into(),
            if is_exa {
                tr!("● активен · с ключом", "● active · API key").into()
            } else {
                tr!("API-ключ", "API key").into()
            },
        ),
        (
            "Tavily".into(),
            if is_tavily {
                tr!("● активен · с ключом", "● active · API key").into()
            } else {
                tr!("API-ключ", "API key").into()
            },
        ),
        (
            "Keenable".into(),
            match keenable_state {
                Some(true) => tr!("● активен · с ключом", "● active · API key").into(),
                Some(false) => tr!("● активен · без ключа", "● active · keyless").into(),
                None => tr!("MCP · ключ или без", "MCP · key or keyless").into(),
            },
        ),
        (
            tr!("Выключить веб-поиск", "Disable web search").into(),
            if is_disabled {
                tr!("○ выключен", "○ disabled").into()
            } else {
                tr!("отключить", "turn off").into()
            },
        ),
    ];
    let title = format!(
        "{} · {}",
        tr!("Веб-поиск", "Web search"),
        settings.status_summary()
    );
    match screen.choose_columns(&title, &rows)? {
        Some(0) => {
            if let Some(query) =
                screen.ask_text(tr!("Найти в интернете", "Search the web"), false)?
            {
                show_web_search(screen, settings, history, &query)?;
            }
            Ok(false)
        }
        Some(1) => {
            *settings = web::Settings::builtin();
            screen.notice(tr!(
                "Mwmbl выбран. Запросы будут отправляться на api.mwmbl.org.",
                "Mwmbl selected. Queries will be sent to api.mwmbl.org."
            ));
            Ok(true)
        }
        Some(2) => {
            let candidate = web::Settings::searx(web::LOCAL_SEARX.to_owned());
            match run_web_search(
                screen,
                &candidate,
                "Rust programming language",
                tr!("Проверяю локальный SearXNG…", "Checking local SearXNG…"),
            )? {
                Some(Ok(_)) => {
                    *settings = candidate;
                    screen.notice(tr!(
                        "Локальный SearXNG подключён · 127.0.0.1:8080",
                        "Local SearXNG connected · 127.0.0.1:8080"
                    ));
                    Ok(true)
                }
                Some(Err(error)) => {
                    chat_error(history, tr!("Локальный SearXNG", "Local SearXNG"), error);
                    Ok(false)
                }
                None => Ok(false),
            }
        }
        Some(3) => {
            let Some(address) = screen.ask_text(tr!("URL SearXNG", "SearXNG URL"), false)? else {
                return Ok(false);
            };
            match web::parse_searx(address.trim()) {
                Ok(address) => {
                    *settings = web::Settings::searx(address);
                    Ok(true)
                }
                Err(error) => {
                    chat_error(history, tr!("Веб-поиск", "Web search"), error);
                    Ok(false)
                }
            }
        }
        Some(index @ 4..=6) => {
            let provider_name = ["Brave Search", "Exa", "Tavily"][index - 4];
            let label = trf!("API-ключ {}", "{} API key", provider_name);
            let Some(key) = screen.ask_text(&label, true)? else {
                return Ok(false);
            };
            let key = key.trim().to_owned();
            *settings = match index {
                4 => web::Settings::brave(key),
                5 => web::Settings::exa(key),
                _ => web::Settings::tavily(key),
            };
            Ok(true)
        }
        Some(7) => {
            let Some(key) = screen.ask_text(
                tr!(
                    "API-ключ Keenable (Enter — без ключа)",
                    "Keenable API key (Enter for keyless)"
                ),
                true,
            )?
            else {
                return Ok(false);
            };
            let trimmed = key.trim();
            let has_key = !trimmed.is_empty();
            *settings = web::Settings::keenable(has_key.then(|| trimmed.to_owned()));
            if has_key {
                screen.notice(tr!(
                    "Keenable выбран (с API-ключом). Поиск и чтение страниц идут через api.keenable.ai/mcp.",
                    "Keenable selected (with API key). Search and page fetch use api.keenable.ai/mcp."
                ));
            } else {
                screen.notice(tr!(
                    "Keenable выбран (без ключа). Запросы идут через api.keenable.ai/mcp.",
                    "Keenable selected (keyless). Requests use api.keenable.ai/mcp."
                ));
            }
            Ok(true)
        }
        Some(8) => {
            *settings = web::Settings::default();
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub(super) fn show_web_search(
    screen: &mut ui::Screen,
    settings: &web::Settings,
    history: &mut Vec<Message>,
    query: &str,
) -> Result<()> {
    let title = tr!("Веб-поиск", "Web search");
    match run_web_search(
        screen,
        settings,
        query,
        tr!("Ищу в интернете…", "Searching the web…"),
    )? {
        Some(Ok(text)) => screen.report(title, &text),
        Some(Err(error)) => {
            chat_error(history, title, error);
            Ok(())
        }
        None => {
            screen.notice(tr!("Поиск отменён.", "Search canceled."));
            Ok(())
        }
    }
}

pub(super) fn run_web_search(
    screen: &mut ui::Screen,
    settings: &web::Settings,
    query: &str,
    label: &str,
) -> Result<Option<Result<String>>> {
    let settings = settings.clone();
    let query = query.to_owned();
    screen.wait_for_web(label, move |_| web::search(&settings, &query))
}

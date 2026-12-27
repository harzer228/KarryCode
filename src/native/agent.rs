use super::commands::{Flow, no_model_label, project_location};
use super::files::attach_files;
use super::*;

struct UserSubmission {
    content: String,
    display: Option<String>,
    parts: Vec<draft::PreparedPart>,
    attachment_bytes: usize,
    draft: Option<draft::Draft>,
}

pub(super) struct WorkspaceEnv {
    pub(super) skills: skills::Catalog,
    pub(super) registry: extensions::Registry,
    pub(super) packs: Vec<(String, appearance::Appearance)>,
    pub(super) hub: mcp::Hub,
}

pub(super) struct Agent<'a> {
    pub(super) hub: mcp::Hub,
    pub(super) skills: skills::Catalog,
    pub(super) proposed_plan: Option<String>,
    pub(super) planning: bool,
    pub(super) diagnose: bool,
    pub(super) history: Vec<Message>,
    pub(super) temporary: bool,
    pub(super) wire: WireCalls,
    pub(super) resume_turn: bool,
    pub(super) images: Vec<Visual>,
    #[cfg(windows)]
    pub(super) desktop: Option<desktop::Session>,
    pub(super) preview: Option<preview::Preview>,
    pub(super) browser: Option<browser::Browser>,
    #[cfg(windows)]
    pub(super) desktop_access: desktop::Access,
    #[cfg(windows)]
    pub(super) desktop_owner: Option<u128>,
    pub(super) browser_enabled: bool,
    pub(super) batch_undo: Option<changes::Batch>,
    pub(super) undo_baseline: Option<writes::Baseline>,
    pub(super) baseline: writes::Baseline,
    pub(super) writes: writes::Writes,
    pub(super) pending_cd: Option<PathBuf>,
    pub(super) pending_new_tab_cd: Option<PathBuf>,
    pub(super) pending_tab_cmd: Option<tabs::TabCommand>,
    pub(super) pending_open_session: Option<usize>,
    pub(super) pending_delete_session: Option<usize>,
    pub(super) pending_message_action: Option<(usize, ui::MessageAction)>,
    pub(super) resend_prompt: Option<String>,
    pub(super) index: usize,
    pub(super) session_id: u128,
    pub(super) title: Option<String>,
    pub(super) tabs: tabs::Tabs,
    pub(super) tab_states: std::collections::HashMap<u128, tabs::TabState>,
    title_tx: std::sync::mpsc::Sender<(u128, Option<String>)>,
    title_rx: std::sync::mpsc::Receiver<(u128, Option<String>)>,
    pub(super) pending_titles: std::collections::HashSet<u128>,
    pub(super) close_after_turn: bool,
    pub(super) bundle: PathBuf,
    pub(super) directory: PathBuf,
    pub(super) safe_ui: bool,
    pub(super) recovery: bool,
    pub(super) model_files: model_config::ModelFiles,
    pub(super) wire_route: Option<(u32, Protocol, String, String)>,
    pub(super) plan: work_plan::WorkPlan,
    pub(super) choice: Option<model_config::Choice>,
    pub(super) efforts: effort::Efforts,
    pub(super) keys: events::KeyGen,
    pub(super) runtime: runtime::Runtime,
    pub(super) pool: runtime::Pool,
    pub(super) bg_turns: std::collections::HashMap<u128, turn::BackgroundTurn>,
    pub(super) results: project_tools::Results,
    pub(super) creator: extensions::Creator,
    pub(super) authoring: bool,
    pub(super) plugins: plugins::Session,
    pub(super) registry: extensions::Registry,
    pub(super) packs: Vec<(String, appearance::Appearance)>,
    pub(super) workspace_pool: std::collections::HashMap<PathBuf, WorkspaceEnv>,
    pub(super) tab_sync_sigs: std::collections::HashMap<u128, u64>,
    pub(super) last_check: Option<String>,
    pub(super) last_config_error: Option<String>,
    pub(super) last_project_warning: Option<String>,
    pub(super) theme: ui::theme::Theme,
    pub(super) screen: ui::Screen,
    pub(super) state: State,
    pub(super) profile: &'a mut crate::profile::Profile,
    pub(super) root: &'a Path,
    pub(super) workspace: &'a mut PathBuf,
}

pub fn run(
    profile: &mut crate::profile::Profile,
    root: &Path,
    workspace: &mut PathBuf,
    task: Option<String>,
    launch: Launch,
) -> Result<()> {
    let mut agent =
        Agent::start(profile, root, workspace, task, launch).map_err(super::StartupError)?;
    agent.main_loop()?;
    agent.screen.finish_headless()
}

impl<'a> Agent<'a> {
    fn start(
        profile: &'a mut crate::profile::Profile,
        root: &'a Path,
        workspace: &'a mut PathBuf,
        task: Option<String>,
        launch: Launch,
    ) -> Result<Self> {
        crate::platform::require_standard_user()?;
        update::cleanup_old_binary();
        let recovery = launch.recovery();
        let (mut state, recovery_warning) = load_start_state(profile.work.path(), recovery)?;
        let safe_ui = launch != Launch::Normal;
        let mut model_files = model_config::ModelFiles::new(root);
        let config_at_start = if recovery {
            Ok(false)
        } else {
            model_files.refresh(&mut state)
        };
        if task.is_some()
            && let Err(error) = &config_at_start
        {
            bail!("{error:#}");
        }
        #[cfg(windows)]
        tasks::suppress_loader_dialogs();
        let mut screen = match task {
            Some(task) => ui::Screen::headless(task),
            None => ui::Screen::open()?,
        };
        let theme = if safe_ui {
            ui::theme::Theme::default()
        } else {
            ui::theme::Theme::load(profile.work.path())
        };
        screen.set_theme(theme);
        screen.set_reply_metrics(state.settings.reply_metrics);
        screen.set_animations(state.settings.animations);
        if safe_ui || recovery {
            screen.disable_animations();
        }
        if !recovery {
            let def_mode = state.settings.default_permission_mode;
            screen.set_default_permission_mode(def_mode);
            screen.set_permission_mode(def_mode);
        }
        let current_directory = workspace.canonicalize()?;
        let directory = current_directory.as_path();
        let bundle = root.canonicalize()?;
        if screen.is_headless() {
            ensure!(
                !model_config::unapproved_project(&state, directory)?,
                "{}",
                tr!(
                    "Одобри конфиг проекта интерактивно через /config.",
                    "Approve this project configuration interactively through /config."
                )
            );
            let headless_session = Session::default();
            ensure!(
                effort::resolve_in(
                    &state,
                    directory,
                    &headless_session,
                    DialogMode::Agent,
                    false
                )?
                .is_some(),
                "{}",
                crate::setup_first()
            );
        } else if !recovery
            && state.connections.is_empty()
            && let Some(setup) = onboarding::run(&mut screen, &state)?
        {
            setup.apply(&mut state);
            if config_at_start.is_ok() {
                model_files.write(&state)?;
            }
            save(profile.work.path(), &state)?;
            profile.save()?;
        }
        if matches!(config_at_start, Ok(true)) {
            save(profile.work.path(), &state)?;
            profile.save()?;
        }
        let (project, portable) = project_location(&bundle, directory);
        let index = state.sessions.iter().rposition(|session| {
            session.project == project && session.portable == portable && !session.archived
        });
        let index = match index {
            Some(idx) => {
                if state.sessions[idx].messages.is_empty()
                    && state.sessions[idx].last_timestamp().is_none()
                {
                    state.sessions[idx].touch(now_unix_secs());
                }
                idx
            }
            None => {
                let id = tabs::fresh_id()?;
                let now = now_unix_secs();
                state.sessions.push(Session {
                    id: Some(tabs::format_id(id)),
                    project,
                    portable,
                    messages: vec![],
                    mode: DialogMode::Agent,
                    created_at: (now > 0).then_some(now),
                    updated_at: (now > 0).then_some(now),
                    ..Default::default()
                });
                state.sessions.len() - 1
            }
        };
        let batch_undo: Option<changes::Batch> = None;
        let undo_baseline: Option<writes::Baseline> = None;
        let baseline = writes::Baseline::default();
        let writes = writes::Writes::default();
        let browser_enabled = true;
        #[cfg(windows)]
        let desktop_access = desktop::Access::default();
        let browser = None;
        let preview: Option<preview::Preview> = None;
        #[cfg(windows)]
        let desktop: Option<desktop::Session> = None;
        let images = Vec::new();
        let resume_turn = false;
        let wire = std::collections::BTreeMap::new();
        let wire_route = None;
        // Headless runs behave like /temporary: a fresh Agent chat that is never saved.
        let temporary = recovery || screen.is_headless();
        let session_id = if temporary {
            tabs::fresh_id()?
        } else {
            tabs::session_id(&state.sessions[index]).unwrap_or(tabs::fresh_id()?)
        };
        screen.set_session_key(session_id);
        let tabs_state = tabs::Tabs::new(session_id);
        let tab_states = std::collections::HashMap::new();
        let mut history = if temporary {
            Vec::new()
        } else {
            state.sessions[index].messages.clone()
        };
        if !temporary {
            screen.set_dialog_mode(state.sessions[index].mode);
        }
        if recovery {
            screen.set_recovery();
        }
        let diagnose = false;
        let saved = (!temporary).then(|| &state.sessions[index]);
        let title = saved.and_then(|session| session.title.clone());
        let plan = saved.map_or_else(work_plan::WorkPlan::default, |session| session.plan.clone());
        let proposed_plan = saved.and_then(|session| session.proposal.clone());
        let planning = proposed_plan.is_some();
        let choice = saved.and_then(|session| session.model.clone());
        let efforts =
            saved.map_or_else(effort::Efforts::default, |session| session.efforts.clone());
        screen.set_planning(planning);
        let results = saved.map_or_else(project_tools::Results::default, |session| {
            project_tools::Results::from_persisted(&session.results)
        });
        let creator = extensions::Creator::default();
        let authoring = false;
        let registry = if recovery {
            extensions::Registry::default()
        } else {
            extensions::Registry::load(root, directory, &state.settings.extensions)
        };
        let packs = if safe_ui {
            Vec::new()
        } else {
            registry.appearances()
        };
        restore_appearance(&mut screen, &packs, &state.settings)?;
        let last_check: Option<String> = None;
        let mut skills = if recovery {
            skills::Catalog { skills: Vec::new() }
        } else {
            skills::discover(directory, root)
        };
        registry.skills(&mut skills);
        if !recovery && mcp::configured() {
            screen.busy(tr!("Запускаю MCP-серверы…", "Starting MCP servers…"))?;
        }
        let hub = if recovery {
            mcp::Hub::default()
        } else {
            mcp::Hub::load(directory)
        };
        if recovery {
            screen.set_temporary(true);
            screen.localized_notice(
                "Безопасный запуск. Временный чат без инструментов. /help — команды, /exit — выход.",
                "Recovery mode. Temporary chat without tools. /help for commands, /exit to quit.",
            );
        } else {
            screen.set_temporary(temporary);
        }
        if !recovery && state.connections.is_empty() {
            screen.localized_notice(
                "Сначала добавь подключение в /provider, затем модель в /model.",
                "Add a connection in /provider, then add a model in /model.",
            );
        } else if hub.statuses().is_empty() && hub.errors().is_empty() {
            screen.localized_notice(
                "Готов. /help — команды. История сохраняется на компьютере.",
                "Ready. /help for commands. History is saved locally.",
            );
        } else {
            let mut summary = hub.summary();
            for error in hub.errors() {
                summary.push_str(" · ");
                summary.push_str(error);
            }
            screen.notice(&summary);
        }
        if let Err(error) = config_at_start {
            chat_error(
                &mut history,
                tr!("Конфиг моделей", "Model configuration"),
                format_args!("{error:#}"),
            );
        }
        if let Some(error) = recovery_warning {
            chat_error(
                &mut history,
                tr!(
                    "Сохранённые настройки недоступны",
                    "Saved settings unavailable"
                ),
                error,
            );
        }
        if !recovery
            && !safe_ui
            && !screen.is_headless()
            && let Some(rx) = update::spawn_background_check(profile.work.path().to_path_buf())
        {
            screen.attach_update_check(rx);
        }
        let last_config_error = None;
        let last_project_warning = None;
        let mut rt = runtime::Runtime::default();
        rt.set_active_session(session_id);
        let (title_tx, title_rx) = std::sync::mpsc::channel();

        Ok(Self {
            recovery,
            authoring,
            batch_undo,
            undo_baseline,
            baseline,
            writes,
            pending_cd: None,
            pending_new_tab_cd: None,
            pending_tab_cmd: None,
            pending_open_session: None,
            pending_delete_session: None,
            pending_message_action: None,
            resend_prompt: None,
            browser,
            browser_enabled,
            bundle,
            choice,
            creator,
            diagnose,
            history,
            hub,
            images,
            index,
            session_id,
            title,
            tabs: tabs_state,
            tab_states,
            title_tx,
            title_rx,
            pending_titles: std::collections::HashSet::new(),
            close_after_turn: false,
            last_check,
            last_config_error,
            last_project_warning,
            model_files,
            packs,
            workspace_pool: std::collections::HashMap::new(),
            tab_sync_sigs: std::collections::HashMap::new(),
            plan,
            planning,
            preview,
            profile,
            proposed_plan,
            registry,
            plugins: Default::default(),
            results,
            resume_turn,
            root,
            safe_ui,
            screen,
            skills,
            state,
            temporary,
            theme,
            wire,
            wire_route,
            workspace,
            efforts,
            keys: events::KeyGen::for_session(session_id),
            runtime: rt,
            pool: runtime::Pool::default(),
            bg_turns: std::collections::HashMap::new(),
            directory: current_directory,
            #[cfg(windows)]
            desktop,
            #[cfg(windows)]
            desktop_access,
            #[cfg(windows)]
            desktop_owner: None,
        })
    }

    fn main_loop(&mut self) -> Result<()> {
        loop {
            let _ = self.poll_background_turns()?;
            if let Some(bg) = self.bg_turns.remove(&self.session_id) {
                self.sync_tab_bar();
                let turn_mode = bg.turn_mode;
                let mut turn_provider = bg.resolved.provider.clone();
                if let Ok(Some(effective)) =
                    self.resolve_effective(self.directory.as_path(), self.screen.dialog_mode())
                {
                    turn_provider.reasoning = effective.provider.reasoning;
                }
                sync_limits(&mut self.screen, &turn_provider);
                let outcome = self.resume_background_turn(bg)?;
                self.handle_turn_outcome(turn_mode, &turn_provider, outcome)?;
                continue;
            }
            if let Some(error) = self.profile.take_background_error() {
                self.screen.notice(&error);
            }
            let directory_copy = self.directory.clone();
            let directory = directory_copy.as_path();
            self.reload_models()?;
            let displayed_resolved = self.resolve_effective(directory, self.screen.dialog_mode());
            let displayed_warning = displayed_resolved
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .and_then(|resolved| resolved.warning.clone());
            let current_connection = displayed_resolved
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .map(|resolved| resolved.provider.connection.id);
            if displayed_warning != self.last_project_warning {
                if let Some(warning) = &displayed_warning {
                    chat_error(
                        &mut self.history,
                        tr!("Конфиг проекта", "Project configuration"),
                        warning,
                    );
                }
                self.last_project_warning = displayed_warning;
            }
            let preferences = self.preferences();
            self.flush_default_permission()?;
            if !self.temporary
                && let Some(idx) = self.find_session_index(self.session_id)
                && self.state.sessions[idx].mode != self.screen.dialog_mode()
            {
                self.index = idx;
                self.state.sessions[idx].mode = self.screen.dialog_mode();
                save(self.profile.work.path(), &self.state)?;
                self.profile.save_background()?;
            }
            let mcp_tools = self.hub.tools();
            let label = if let Ok(Some(resolved)) = displayed_resolved {
                let provider = resolved.provider;
                sync_limits(&mut self.screen, &provider);
                let mut mode = self
                    .state
                    .request_mode(&provider, self.diagnose, self.planning);
                mode.headless = self.screen.is_headless();
                mode.creator = self.authoring && !self.diagnose && !self.planning;
                mode.browser = self.browser_enabled;
                mode.mcp = !mcp_tools.is_empty();
                let tools = self.registry.tools(mode);
                let mut mention_sources: Vec<ui::MentionSource> = self
                    .skills
                    .skills
                    .iter()
                    .map(|skill| ui::MentionSource {
                        kind: ui::MentionKind::Skill,
                        name: skill.name.clone(),
                        description: skill.description.clone(),
                    })
                    .collect();
                if !provider.chat_only {
                    for tool_name in tools::names(mode) {
                        mention_sources.push(ui::MentionSource {
                            kind: ui::MentionKind::Tool,
                            name: tool_name.to_owned(),
                            description: String::new(),
                        });
                    }
                    if !self.diagnose && !self.planning && !self.recovery {
                        for (name, description) in
                            plugins::tool_summaries(&self.state.settings.plugins, directory)
                        {
                            mention_sources.push(ui::MentionSource {
                                kind: ui::MentionKind::Tool,
                                name: name.clone(),
                                description: description.clone(),
                            });
                        }
                    }
                    for ext in &tools {
                        mention_sources.push(ui::MentionSource {
                            kind: ui::MentionKind::Tool,
                            name: ext.name.clone(),
                            description: ext.description.clone(),
                        });
                    }
                    for mcp_tool in &mcp_tools {
                        let desc = if mcp_tool.description.is_empty() {
                            mcp_tool.server.clone()
                        } else {
                            format!("{} · {}", mcp_tool.server, mcp_tool.description)
                        };
                        mention_sources.push(ui::MentionSource {
                            kind: ui::MentionKind::McpTool,
                            name: mcp_tool.name.clone(),
                            description: desc,
                        });
                    }
                }
                self.screen.sync_mentions(mention_sources);
                let sync_sig = self.idle_sync_signature(
                    directory,
                    &provider,
                    mode,
                    &preferences,
                    &tools,
                    &mcp_tools,
                );
                let cached_ok = self.tab_sync_sigs.get(&self.session_id) == Some(&sync_sig)
                    && self.screen.has_synced_context();
                if !cached_ok {
                    let extra = self.build_turn_context(directory, &self.plan, mode, &preferences);
                    let request = prepare_work_request_with_extensions(
                        &provider,
                        &self.history,
                        mode,
                        &extra,
                        &self.wire,
                        &tools,
                    );
                    self.screen.sync_request(&request, &provider, &self.history);
                    self.tab_sync_sigs.insert(self.session_id, sync_sig);
                }
                format!(
                    "{} / {}",
                    provider.connection.display_name(&self.state.connections),
                    provider.model
                )
            } else {
                self.tab_sync_sigs.remove(&self.session_id);
                self.screen.set_limits(0, 0, 0, Reasoning::ProviderDefault);
                self.screen.set_input_estimate(None);
                let mut mention_sources: Vec<ui::MentionSource> = self
                    .skills
                    .skills
                    .iter()
                    .map(|skill| ui::MentionSource {
                        kind: ui::MentionKind::Skill,
                        name: skill.name.clone(),
                        description: skill.description.clone(),
                    })
                    .collect();
                if self.screen.dialog_mode() == DialogMode::Agent {
                    let fallback_mode = RequestMode {
                        diagnose: self.diagnose,
                        planning: self.planning,
                        browser: self.browser_enabled,
                        search: self.state.web.enabled(),
                        mcp: !mcp_tools.is_empty(),
                        desktop: cfg!(windows) && self.state.settings.desktop,
                        ..RequestMode::default()
                    };
                    for tool_name in tools::names(fallback_mode) {
                        mention_sources.push(ui::MentionSource {
                            kind: ui::MentionKind::Tool,
                            name: tool_name.to_owned(),
                            description: String::new(),
                        });
                    }
                }
                self.screen.sync_mentions(mention_sources);
                if self.recovery {
                    tr!("Сохранённая модель не найдена", "No saved model was found").into()
                } else {
                    no_model_label(&self.state).into()
                }
            };
            self.screen.sync_overview(&self.plan, directory);
            self.screen.set_overview_mcp(self.hub.statuses());
            self.screen.set_start_info(ui::StartInfo {
                plugins: if self.recovery {
                    Vec::new()
                } else {
                    extensions::plugins::enabled_ids(&self.state.settings.plugins, directory)
                },
                mcp_count: self.hub.statuses().iter().filter(|s| s.running).count(),
                skills_count: self.skills.skills.len(),
            });
            self.screen.set_background_active(
                !self.bg_turns.is_empty() || !self.pending_titles.is_empty(),
            );
            self.sync_tab_bar();
            let input_opt = if let Some(resend) = self.resend_prompt.take() {
                Some(resend)
            } else {
                loop {
                    let input =
                        self.screen
                            .input(&self.history, &label, directory, self.diagnose)?;
                    if input.as_deref().and_then(tabs::parse_control)
                        != Some(tabs::TabCommand::PollBg)
                    {
                        break input;
                    }
                    if self.poll_background_turns()? {
                        self.sync_tab_bar();
                    } else {
                        self.screen.resume_bg_poll = true;
                    }
                    self.screen.set_background_active(
                        !self.bg_turns.is_empty() || !self.pending_titles.is_empty(),
                    );
                }
            };
            self.flush_default_permission()?;
            if let Some((msg_idx, action)) = self.screen.take_message_action() {
                self.apply_message_action(msg_idx, action, directory)?;
                continue;
            }
            let Some(mut input) = input_opt else {
                break;
            };
            if let Some(tab_cmd) = tabs::parse_control(&input) {
                if tab_cmd == tabs::TabCommand::PollBg {
                    let _ = self.poll_background_turns()?;
                } else {
                    self.handle_tab_command(tab_cmd)?;
                }
                continue;
            }
            if !self.recovery
                && let Some(("/panels", requested)) = catalog::parse(&input)
            {
                if self.planning {
                    self.screen.notice(tr!(
                        "Панели недоступны в /plan.",
                        "Panels are unavailable in /plan."
                    ));
                    continue;
                }
                match appearance::panel(
                    &mut self.screen,
                    &self.packs,
                    requested,
                    &self.plan,
                    self.last_check.as_deref(),
                ) {
                    Ok(Some(appearance::PanelAction::Command(command))) => input = command,
                    Ok(Some(appearance::PanelAction::Tool(name, args))) => {
                        self.registry = extensions::Registry::load(
                            self.root,
                            directory,
                            &self.state.settings.extensions,
                        );
                        if !self.diagnose
                            && self.screen.dialog_mode() == DialogMode::Agent
                            && let Some(tool) = self
                                .registry
                                .tools(RequestMode::default())
                                .into_iter()
                                .find(|tool| tool.name == name)
                                .and_then(|tool| tool.native)
                        {
                            match tool.call(
                                &mut self.screen,
                                directory,
                                args,
                                &self.writes,
                                &mut self.baseline,
                                &mut self.batch_undo,
                                &mut self.undo_baseline,
                            ) {
                                Ok(content) => {
                                    self.last_check = Some(content.chars().take(2_000).collect());
                                    self.history.push(Message {
                                        role: "event".into(),
                                        content: self.results.inline(content),
                                        ..Default::default()
                                    });
                                }
                                Err(error) => chat_error(
                                    &mut self.history,
                                    tr!("Ошибка расширения", "Extension error"),
                                    format_args!("{error:#}"),
                                ),
                            }
                        } else {
                            self.screen.notice(tr!(
                                "Инструмент панели недоступен в этом режиме.",
                                "Panel tool unavailable in this mode."
                            ));
                        }
                        continue;
                    }
                    Ok(None) => continue,
                    Err(error) => {
                        self.screen.notice(&format!("{error:#}"));
                        continue;
                    }
                }
            }
            let submitted_at = std::time::Instant::now();
            let command = if input.contains('\n') {
                ""
            } else {
                input.trim_end()
            };
            let is_desktop_stop = {
                #[cfg(windows)]
                {
                    command == desktop::STOP_COMMAND
                }
                #[cfg(not(windows))]
                {
                    false
                }
            };
            if !is_desktop_stop && self.recovery && !recovery_allows(command) {
                self.screen.notice(tr!(
                    "Команда выключена в безопасном запуске.",
                    "Command disabled in recovery mode."
                ));
                continue;
            }
            if !is_desktop_stop && self.planning && !permissions::plan_allows_command(command) {
                self.screen.notice(tr!(
                    "Команда недоступна в /plan.",
                    "Command unavailable in /plan."
                ));
                continue;
            }

            let implementation = match self.command(command, &label, current_connection)? {
                Flow::Next => continue,
                Flow::Quit => break,
                Flow::Turn(implementation) => implementation,
            };
            let turn_mode = self.screen.dialog_mode();
            self.reload_models()?;
            let resolved = self.resolve_effective(directory, turn_mode);
            let turn_resolved = match resolved {
                Ok(Some(resolved)) => resolved,
                Err(error) => {
                    chat_error(
                        &mut self.history,
                        tr!("Конфиг проекта", "Project configuration"),
                        format_args!("{error:#}"),
                    );
                    continue;
                }
                Ok(None) => {
                    chat_error(
                        &mut self.history,
                        tr!("Модель", "Model"),
                        if self.recovery {
                            tr!(
                                "Для временного чата нужна сохранённая модель по умолчанию.",
                                "The recovery chat needs a saved default model."
                            )
                        } else if self.state.connections.is_empty() {
                            tr!(
                                "Создай подключение в /provider, затем добавь модель в /model.",
                                "Add a connection in /provider, then add a model in /model."
                            )
                        } else {
                            tr!("Выбери модель в /model.", "Choose a model in /model.")
                        },
                    );
                    continue;
                }
            };
            let turn_provider = turn_resolved.provider.clone();
            let continuing = catalog::parse(command).is_some_and(|(key, _)| key == "/continue");
            let route = (
                turn_provider.connection.id,
                turn_provider.connection.protocol,
                turn_provider.connection.url.clone(),
                turn_provider.model.clone(),
            );
            if self
                .wire_route
                .as_ref()
                .is_some_and(|previous| previous != &route)
            {
                self.wire.clear();
                self.images.clear();
            }
            self.wire_route = Some(route);

            if self.planning && !continuing {
                self.proposed_plan = None;
            }
            let tools_enabled = !self.recovery && turn_mode == DialogMode::Agent;
            let Some(submission) =
                self.user_message(command, &input, implementation, tools_enabled)
            else {
                continue;
            };
            let UserSubmission {
                mut content,
                mut display,
                parts: mut user_parts,
                attachment_bytes,
                draft: pending_draft,
            } = submission;
            if !continuing
                && !self.recovery
                && let Some((mode_cmd, cleaned)) = catalog::extract_inline_mode_command(&content)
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
                if display.is_none() {
                    display = Some(content.clone());
                }
                content = cleaned;
                for part in &mut user_parts {
                    if let draft::PreparedPart::Text(text) = part
                        && let Some((_, cleaned_part)) = catalog::extract_inline_mode_command(text)
                    {
                        *text = cleaned_part;
                    }
                }
            }
            let greeting_turn = !continuing
                && !turn_resolved.provider.chat_only
                && user_parts
                    .iter()
                    .all(|p| matches!(p, draft::PreparedPart::Text(_)))
                && attachment_bytes == 0
                && prompts::greeting_only(&content);
            let prepared_check = draft::Prepared {
                content: content.clone(),
                display: display.clone(),
                parts: user_parts.clone(),
                attachment_bytes,
            };
            if !continuing && prepared_check.has_images() {
                if !turn_provider.vision {
                    let labels = prepared_check.image_labels();
                    let choice = self.screen.vision_unsupported_menu(&labels)?;
                    if let Some(mut draft) = pending_draft {
                        match choice {
                            Some(0) => {
                                self.screen.restore_draft(draft);
                                self.screen.stage_input("/model".into());
                            }
                            Some(1) => {
                                draft.remove_images();
                                self.screen.restore_draft(draft);
                            }
                            _ => {
                                self.screen.restore_draft(draft);
                            }
                        }
                    }
                    continue;
                }
                if let Err(error) =
                    prepared_check.validate_images_for(turn_provider.connection.protocol)
                {
                    chat_error(&mut self.history, tr!("Изображение", "Image"), error);
                    if let Some(draft) = pending_draft {
                        self.screen.restore_draft(draft);
                    }
                    continue;
                }
            }
            if !continuing {
                self.history.push(Message {
                    role: "user".into(),
                    content,
                    reasoning: None,
                    display,
                    user_parts,
                    attachment_bytes: Some(attachment_bytes),
                    ..Default::default()
                });
                // Pre-check serialized message size & model input budget before starting turn so a failed draft is preserved intact.
                let mut check_mode =
                    self.state
                        .request_mode(&turn_provider, self.diagnose, self.planning);
                check_mode.headless = self.screen.is_headless();
                check_mode.creator = self.authoring && !self.diagnose && !self.planning;
                check_mode.browser = self.browser_enabled;
                check_mode.mcp = !self.hub.tools().is_empty();
                let check_extra =
                    self.build_turn_context(directory, &self.plan, check_mode, &preferences);
                let check_tools =
                    if turn_provider.chat_only || self.state.settings.extensions.is_empty() {
                        Vec::new()
                    } else {
                        self.registry.tools(check_mode)
                    };
                let precheck = prepare_work_request_with_extensions(
                    &turn_provider,
                    &self.history,
                    check_mode,
                    &check_extra,
                    &self.wire,
                    &check_tools,
                );
                if !compact::needed(&turn_provider, &precheck)
                    && let Err(error) = precheck
                {
                    self.history.pop();
                    chat_error(
                        &mut self.history,
                        tr!("Параметры запроса", "Request setup"),
                        error,
                    );
                    if let Some(draft) = pending_draft {
                        self.screen.restore_draft(draft);
                    }
                    continue;
                }
            }
            self.resume_turn = false;
            self.keys.next_turn();
            self.tabs.set_busy(self.session_id, true);
            self.sync_tab_bar();
            self.screen.begin_turn(submitted_at);
            self.screen.set_turn_model(&turn_provider.model);
            self.maybe_spawn_tab_title(&turn_resolved.provider);

            let outcome = self.run_turn(&turn_resolved, turn_mode, &label, greeting_turn)?;
            self.handle_turn_outcome(turn_mode, &turn_provider, outcome)?;
        }
        // A submitted prompt remains part of its session even if the user
        // exits while another tab is still waiting for a response.
        let mut changed = false;
        for sid in self.bg_turns.keys().copied().collect::<Vec<_>>() {
            changed |= self.stop_background(sid);
        }
        if changed {
            save(self.profile.work.path(), &self.state)?;
            self.profile.save_background()?;
        }
        Ok(())
    }

    fn handle_turn_outcome(
        &mut self,
        turn_mode: DialogMode,
        turn_provider: &Provider,
        outcome: turn::TurnOutcome,
    ) -> Result<()> {
        match outcome {
            turn::TurnOutcome::Parked(tab_cmd) => {
                if tab_cmd == tabs::TabCommand::New
                    && let Some(next_dir) = self.pending_new_tab_cd.take()
                {
                    self.open_new_tab_in(next_dir)?;
                } else {
                    self.handle_tab_command(tab_cmd)?;
                }
            }
            turn::TurnOutcome::ParkedOpenSession(session_index) => {
                if session_index < self.state.sessions.len() {
                    self.open_session_tab(session_index)?;
                }
            }
            turn::TurnOutcome::ParkedCommand(cmd) => {
                let label = turn_provider.model.clone();
                let conn = Some(turn_provider.connection.id);
                let _ = self.command(&cmd, &label, conn)?;
            }
            turn::TurnOutcome::ParkedFork { index } => {
                let dir = self.directory.clone();
                self.fork_conversation(Some(index), &dir)?;
            }
            turn::TurnOutcome::DeleteActiveSession {
                session_index,
                settings_changed,
            } => {
                self.tabs.set_busy(self.session_id, false);
                self.finish_turn(turn_mode, turn_provider, settings_changed)?;
                let dir = self.directory.clone();
                let _ = self.delete_session(session_index, &dir)?;
            }
            turn::TurnOutcome::MessageAction {
                index,
                action,
                settings_changed,
            } => {
                self.tabs.set_busy(self.session_id, false);
                self.screen.return_queued_to_draft();
                self.finish_turn(turn_mode, turn_provider, settings_changed)?;
                let dir = self.directory.clone();
                self.apply_message_action(index, action, &dir)?;
            }
            turn::TurnOutcome::Finished {
                settings_changed,
                succeeded,
            } => {
                self.tabs.set_busy(self.session_id, false);
                if succeeded {
                    self.screen.arm_queued_for_send();
                } else {
                    self.screen.return_queued_to_draft();
                }
                self.finish_turn(turn_mode, turn_provider, settings_changed)?;
                if let Some(del_idx) = self.pending_delete_session.take() {
                    self.pending_open_session = None;
                    self.pending_tab_cmd = None;
                    self.close_after_turn = false;
                    let dir = self.directory.clone();
                    let _ = self.delete_session(del_idx, &dir)?;
                } else if std::mem::take(&mut self.close_after_turn) {
                    self.pending_open_session = None;
                    self.pending_tab_cmd = None;
                    self.handle_tab_command(tabs::TabCommand::CloseActive)?;
                } else if let Some(open_idx) = self.pending_open_session.take() {
                    if open_idx < self.state.sessions.len() {
                        self.open_session_tab(open_idx)?;
                    }
                } else if let Some(tab_cmd) = self.pending_tab_cmd.take() {
                    self.handle_tab_command(tab_cmd)?;
                } else if let Some(next_dir) = self.pending_cd.take() {
                    self.apply_directory_change(next_dir)?;
                } else if let Some(next_dir) = self.pending_new_tab_cd.take() {
                    self.open_new_tab_in(next_dir)?;
                }
            }
        }
        Ok(())
    }

    fn maybe_spawn_tab_title(&mut self, provider: &Provider) {
        if self.title.is_some()
            || self.pending_titles.contains(&self.session_id)
            || self.recovery
            || self.screen.is_headless()
        {
            return;
        }
        if std::env::var_os("KARRYCODE_NO_AUTO_TITLE").is_some_and(|v| !v.is_empty() && v != "0") {
            return;
        }
        let Some(prompt) = self
            .history
            .iter()
            .rev()
            .find(|msg| {
                msg.role == "user" && !msg.summary && !msg.content.starts_with("Tool result")
            })
            .and_then(tabs::prompt_text_for_title)
            .filter(|text| !text.is_empty() && !prompts::greeting_only(text))
        else {
            return;
        };
        let sid = self.session_id;
        self.pending_titles.insert(sid);
        let provider = provider.clone();
        let tx = self.title_tx.clone();
        let _ = std::thread::Builder::new()
            .name("karrycode-tab-title".into())
            .spawn(move || {
                let result = super::provider::http::generate_tab_title(&provider, &prompt).ok();
                let _ = tx.send((sid, result));
            });
    }

    fn poll_title_updates(&mut self) -> Result<bool> {
        let mut changed = false;
        let mut save_needed = false;
        while let Ok((sid, maybe_title)) = self.title_rx.try_recv() {
            self.pending_titles.remove(&sid);
            let Some(new_title) = maybe_title else {
                continue;
            };
            if sid == self.session_id {
                if self.title.is_none() && !self.history.is_empty() {
                    self.title = Some(new_title.clone());
                    changed = true;
                    if !self.temporary && !self.recovery {
                        let idx = self.sync_session_index();
                        self.state.sessions[idx].title = Some(new_title);
                        save_needed = true;
                    }
                }
            } else if let Some(tab) = self.tab_states.get_mut(&sid) {
                if tab.title.is_none() && !tab.history.is_empty() {
                    tab.title = Some(new_title.clone());
                    changed = true;
                    if !tab.temporary
                        && !self.recovery
                        && let Some(idx) = self.find_session_index(sid)
                    {
                        self.state.sessions[idx].title = Some(new_title);
                        save_needed = true;
                    }
                }
            } else if !self.recovery
                && let Some(idx) = self.find_session_index(sid)
                && self.state.sessions[idx].title.is_none()
                && !self.state.sessions[idx].messages.is_empty()
            {
                self.state.sessions[idx].title = Some(new_title);
                save_needed = true;
            }
        }
        if save_needed && !self.recovery {
            save(self.profile.work.path(), &self.state)?;
            self.profile.save_background()?;
        }
        Ok(changed)
    }

    pub(super) fn poll_background_turns(&mut self) -> Result<bool> {
        let mut changed = self.poll_title_updates()?;
        if self.bg_turns.is_empty() {
            return Ok(changed);
        }
        let ids: Vec<u128> = self.bg_turns.keys().copied().collect();
        let mut finished: Vec<u128> = Vec::new();
        for sid in ids {
            // The foreground owns this tab's history as soon as it is activated.
            if sid == self.session_id {
                continue;
            }
            let Some(bg) = self.bg_turns.get_mut(&sid) else {
                continue;
            };
            if bg.pending_reply.is_some() {
                continue;
            }
            let report = self.runtime.drain_batch(&bg.rx, runtime::EVENT_BATCH_LIMIT);
            if report.dirty {
                changed = true;
            }
            if !self.runtime.accepts(bg.op_key) {
                finished.push(sid);
            }
        }
        let mut save_needed = false;
        for sid in finished {
            let Some(mut bg) = self.bg_turns.remove(&sid) else {
                continue;
            };
            changed = true;
            if let Some(learned) = bg.pool_batch.learned() {
                let conn = bg.resolved.provider.connection.id;
                let limits = &mut self.state.settings.provider_limits;
                if limits.get(&conn).is_none_or(|cur| {
                    learned.count < cur.count
                        || (learned.count == cur.count && cur.estimated && !learned.estimated)
                }) {
                    limits.insert(conn, learned);
                    save_needed = true;
                }
            }
            let (output, finished_reply, interrupted, err_msg) =
                if let Some(st) = self.runtime.state_mut(sid) {
                    (
                        std::mem::take(&mut st.output),
                        st.finished_reply.take(),
                        st.interrupted,
                        st.error.take().map(|(m, _, _)| m),
                    )
                } else {
                    (String::new(), None, false, None)
                };
            if let Some(reply) = finished_reply {
                let native = !reply.calls.is_empty() && !bg.chat_only;
                let fallback = !bg.chat_only && !native && parse_action(&reply.content).is_some();
                if native || fallback {
                    bg.pending_reply = Some(reply);
                    if self.continue_project_reads(&mut bg) {
                        self.bg_turns.insert(sid, bg);
                        continue;
                    }
                    // Mixed rounds, interactive work and approvals wait for the owner.
                    self.runtime.start(bg.op_key);
                    self.runtime.dispatch(runtime::Envelope {
                        key: bg.op_key,
                        payload: runtime::Payload::NeedDecision(runtime::DecisionKind::Approval {
                            title: tr!("Требуется действие во вкладке", "Action needed in tab")
                                .into(),
                            body: String::new(),
                        }),
                    });
                    self.bg_turns.insert(sid, bg);
                    continue;
                }
                self.runtime.retire(bg.op_key);
                self.tabs.set_busy(sid, false);
                if let Some(tab) = self.tab_states.get_mut(&sid) {
                    tab.images.clear();
                    let measured = bg.measurement(&reply);
                    let bg_receipt =
                        tab.ui
                            .complete_background(bg.op_key, measured, reply.usage.reasoning);
                    let entry = tab.history.len();
                    tab.history.push(Message {
                        role: "assistant".into(),
                        content: reply.content.clone(),
                        reasoning: reply.reasoning.clone(),
                        public_summary: reply.public_summary.clone(),
                        receipt: bg_receipt,
                        ..Default::default()
                    });
                    if tab.planning && (!reply.content.trim().is_empty() || !tab.plan.is_empty()) {
                        tab.proposed_plan = Some(if tab.plan.is_empty() {
                            reply.content.clone()
                        } else {
                            format!("{}\n\n{}", tab.plan.render(), reply.content.trim())
                        });
                    }
                    if !reply.raw_reasoning.is_empty() {
                        tab.wire.insert(entry, reply);
                    }
                    if tab.ui.queued.is_some() {
                        tab.ui.submit_queued = true;
                    }
                }
                if !self
                    .tab_states
                    .get(&sid)
                    .is_some_and(|tab| tab.ui.submit_queued)
                {
                    self.runtime.mark_done_unseen(sid);
                }
            } else {
                self.runtime.retire(bg.op_key);
                self.tabs.set_busy(sid, false);
                if let Some(tab) = self.tab_states.get_mut(&sid) {
                    tab.images.clear();
                    tab.ui.stop_background(bg.op_key);
                    super::turn::save_partial_reply(&mut tab.history, output);
                    if !bg.canceled.load(Ordering::Relaxed) {
                        let detail = if interrupted {
                            err_msg.unwrap_or_else(|| InterruptedStream(None).to_string())
                        } else {
                            err_msg.unwrap_or_else(|| "Provider worker stopped".into())
                        };
                        chat_error(
                            &mut tab.history,
                            tr!("Ошибка провайдера", "Provider error"),
                            detail,
                        );
                    }
                    tab.resume_turn = true;
                }
            }
            save_needed |= self.sync_background_session(sid) | bg.settings_changed;
        }
        if save_needed && !self.recovery {
            save(self.profile.work.path(), &self.state)?;
            self.profile.save_background()?;
        }
        Ok(changed)
    }

    fn resolve_dir_for_session(&self, session: &Session) -> (PathBuf, bool) {
        if let Some(dir) = commands::resolve_session_directory(&self.bundle, session) {
            (dir, false)
        } else {
            (self.directory.clone(), !session.project.is_empty())
        }
    }

    fn sync_start_info(&mut self) {
        let dir = self.directory.clone();
        self.screen.set_start_info(ui::StartInfo {
            plugins: if self.recovery {
                Vec::new()
            } else {
                extensions::plugins::enabled_ids(&self.state.settings.plugins, &dir)
            },
            mcp_count: self.hub.statuses().iter().filter(|s| s.running).count(),
            skills_count: self.skills.skills.len(),
        });
    }

    /// Persist the owning tab, including its first turn, without changing the
    /// active session's index, directory or model.
    fn sync_background_session(&mut self, sid: u128) -> bool {
        let Some(tab) = self.tab_states.get(&sid) else {
            return false;
        };
        if tab.temporary || self.recovery {
            return false;
        }
        let existing_idx = self.find_session_index(sid);
        let (project, portable) = existing_idx
            .and_then(|idx| {
                let prev = &self.state.sessions[idx];
                // If the saved session folder was missing on disk (fallback), do not overwrite it.
                if !prev.project.is_empty()
                    && commands::resolve_session_directory(&self.bundle, prev).is_none()
                {
                    Some((prev.project.clone(), prev.portable))
                } else {
                    None
                }
            })
            .unwrap_or_else(|| project_location(&self.bundle, &tab.directory));
        let now = now_unix_secs();
        let (created_at, archived, archived_at) = existing_idx
            .map(|idx| {
                let prev = &self.state.sessions[idx];
                (prev.created_at, prev.archived, prev.archived_at)
            })
            .unwrap_or((None, false, None));
        let session = Session {
            id: Some(tabs::format_id(sid)),
            title: tab.title.clone(),
            project,
            portable,
            messages: tab.history.clone(),
            mode: tab.ui.dialog_mode,
            plan: tab.plan.clone(),
            model: tab.choice.clone(),
            efforts: tab.efforts.clone(),
            proposal: tab.proposed_plan.clone(),
            created_at: created_at.or((now > 0).then_some(now)),
            updated_at: (now > 0).then_some(now),
            archived,
            archived_at,
            results: tab.results.to_persisted(),
        };
        if let Some(idx) = existing_idx {
            self.state.sessions[idx] = session;
        } else {
            self.state.sessions.push(session);
        }
        true
    }

    pub(super) fn find_session_index(&self, id: u128) -> Option<usize> {
        self.state
            .sessions
            .iter()
            .position(|session| tabs::session_id(session) == Some(id))
    }

    pub(super) fn sync_session_index(&mut self) -> usize {
        if let Some(idx) = self.find_session_index(self.session_id) {
            self.index = idx;
            return idx;
        }
        let (project, portable) = project_location(&self.bundle, &self.directory);
        let now = now_unix_secs();
        self.state.sessions.push(Session {
            id: Some(tabs::format_id(self.session_id)),
            project,
            portable,
            messages: Vec::new(),
            mode: self.screen.dialog_mode(),
            created_at: (now > 0).then_some(now),
            updated_at: (now > 0).then_some(now),
            ..Default::default()
        });
        self.index = self.state.sessions.len() - 1;
        self.index
    }

    pub(super) fn sync_tab_bar(&mut self) {
        let items: Vec<tabs::TabBarItem> = self
            .tabs
            .order()
            .iter()
            .map(|&id| {
                let phase = self.runtime.phase(id);
                let done = self.runtime.is_done_unseen(id);
                if id == self.session_id {
                    let title = if self.temporary && self.history.is_empty() {
                        tr!("Временный чат", "Temporary").to_owned()
                    } else {
                        tabs::resolved_title(self.title.as_deref(), &self.history)
                    };
                    tabs::TabBarItem {
                        title,
                        active: true,
                        busy: self.tabs.is_busy(id) || phase.is_busy(),
                        asking: phase.needs_decision(),
                        conflict: phase.is_conflict(),
                        queued: false,
                        done: false,
                        temporary: self.temporary,
                    }
                } else if let Some(st) = self.tab_states.get(&id) {
                    let title = if st.temporary && st.history.is_empty() {
                        tr!("Временный чат", "Temporary").to_owned()
                    } else {
                        tabs::resolved_title(st.title.as_deref(), &st.history)
                    };
                    tabs::TabBarItem {
                        title,
                        active: false,
                        busy: self.tabs.is_busy(id) || phase.is_busy(),
                        asking: st.ui.pending_questions.is_some() || phase.needs_decision(),
                        conflict: phase.is_conflict(),
                        queued: st.ui.submit_queued,
                        done,
                        temporary: st.temporary,
                    }
                } else {
                    tabs::TabBarItem {
                        title: tr!("Новая сессия", "New session").to_owned(),
                        active: false,
                        busy: self.tabs.is_busy(id) || phase.is_busy(),
                        asking: phase.needs_decision(),
                        conflict: phase.is_conflict(),
                        queued: false,
                        done,
                        temporary: false,
                    }
                }
            })
            .collect();
        self.screen.sync_tabs(items, self.tabs.has_closed());
    }

    pub(super) fn stash_active_tab(&mut self) {
        #[cfg(windows)]
        {
            self.desktop_access.end_turn();
            self.desktop = None;
            if self.desktop_owner == Some(self.session_id) {
                self.desktop_owner = None;
            }
            self.screen.desktop_active(false);
        }
        self.preview = None;
        let state = tabs::TabState {
            #[cfg(windows)]
            desktop_access: std::mem::take(&mut self.desktop_access),
            session_id: self.session_id,
            title: self.title.take(),
            history: std::mem::take(&mut self.history),
            directory: self.directory.clone(),
            plan: std::mem::take(&mut self.plan),
            proposed_plan: self.proposed_plan.take(),
            planning: std::mem::take(&mut self.planning),
            diagnose: std::mem::take(&mut self.diagnose),
            temporary: std::mem::take(&mut self.temporary),
            choice: self.choice.take(),
            efforts: std::mem::take(&mut self.efforts),
            wire: std::mem::take(&mut self.wire),
            wire_route: self.wire_route.take(),
            resume_turn: std::mem::take(&mut self.resume_turn),
            images: std::mem::take(&mut self.images),
            batch_undo: self.batch_undo.take(),
            undo_baseline: self.undo_baseline.take(),
            baseline: std::mem::take(&mut self.baseline),
            pending_cd: self.pending_cd.take(),
            results: std::mem::take(&mut self.results),
            authoring: std::mem::take(&mut self.authoring),
            last_check: self.last_check.take(),
            keys: self.keys,
            plugins: std::mem::take(&mut self.plugins),
            browser_enabled: self.browser_enabled,
            ui: self.screen.take_tab_ui(),
        };
        self.tab_states.insert(self.session_id, state);
    }

    pub(super) fn flush_default_permission(&mut self) -> Result<()> {
        if let Some(mode) = self.screen.take_default_permission_changed() {
            self.state.settings.default_permission_mode = mode;
            if !self.recovery {
                save(self.profile.work.path(), &self.state)?;
                self.profile.save_background()?;
            }
        }
        Ok(())
    }

    pub(super) fn activate_tab_state(&mut self, id: u128) -> Result<()> {
        let def_mode = self.state.settings.default_permission_mode;
        let mut missing_saved_dir = false;
        let next = if let Some(saved_tab) = self.tab_states.remove(&id) {
            saved_tab
        } else if let Some(idx) = self.find_session_index(id) {
            let (resolved_dir, missing) = self.resolve_dir_for_session(&self.state.sessions[idx]);
            missing_saved_dir = missing;
            tabs::TabState::from_session(id, &self.state.sessions[idx], resolved_dir)
                .with_permission_mode(def_mode)
        } else {
            tabs::TabState::fresh(id, self.directory.clone(), self.recovery)
                .with_permission_mode(def_mode)
        };
        let old_directory = self.directory.clone();
        let dir_changed = next.directory != old_directory;
        #[cfg(windows)]
        {
            self.desktop_access = next.desktop_access;
        }
        self.plugins = next.plugins;
        self.session_id = next.session_id;
        self.title = next.title;
        self.history = next.history;
        self.directory = next.directory;
        self.plan = next.plan;
        self.proposed_plan = next.proposed_plan;
        self.planning = next.planning;
        self.diagnose = next.diagnose;
        self.temporary = next.temporary || self.recovery;
        self.choice = next.choice;
        self.efforts = next.efforts;
        self.wire = next.wire;
        self.wire_route = next.wire_route;
        self.resume_turn = next.resume_turn;
        self.images = next.images;
        self.batch_undo = next.batch_undo;
        self.undo_baseline = next.undo_baseline;
        self.baseline = next.baseline;
        self.pending_cd = next.pending_cd;
        self.results = next.results;
        self.authoring = next.authoring;
        self.last_check = next.last_check;
        self.keys = next.keys;
        self.browser_enabled = next.browser_enabled;
        self.screen.load_tab_ui(next.ui);
        self.runtime.set_active_session(self.session_id);
        if let Some(note) = self.runtime.take_notification(self.session_id) {
            self.screen.notice(&note);
        } else if missing_saved_dir {
            self.screen.notice(tr!(
                "Папка сессии не найдена — открыта текущая папка.",
                "Session folder not found — opened in current folder."
            ));
        }
        self.screen.set_planning(self.planning);
        self.screen.set_temporary(self.temporary);
        if let Some(idx) = self.find_session_index(self.session_id) {
            self.index = idx;
        }
        if dir_changed {
            *self.workspace = self.directory.clone();
            self.last_project_warning = None;
            if !self.recovery {
                let next_env = if let Some(cached) = self.workspace_pool.remove(&self.directory) {
                    cached
                } else {
                    let mut skills = skills::discover(&self.directory, self.root);
                    let registry = extensions::Registry::load(
                        self.root,
                        &self.directory,
                        &self.state.settings.extensions,
                    );
                    registry.skills(&mut skills);
                    let packs = if self.safe_ui {
                        Vec::new()
                    } else {
                        registry.appearances()
                    };
                    let hub = mcp::Hub::load(&self.directory);
                    WorkspaceEnv {
                        skills,
                        registry,
                        packs,
                        hub,
                    }
                };
                let prev_env = WorkspaceEnv {
                    skills: std::mem::replace(&mut self.skills, next_env.skills),
                    registry: std::mem::replace(&mut self.registry, next_env.registry),
                    packs: std::mem::replace(&mut self.packs, next_env.packs),
                    hub: std::mem::replace(&mut self.hub, next_env.hub),
                };
                if !old_directory.as_os_str().is_empty() {
                    self.workspace_pool.insert(old_directory, prev_env);
                }
                if !self.safe_ui {
                    restore_appearance(&mut self.screen, &self.packs, &self.state.settings)?;
                }
                self.prune_workspace_pool();
            }
        }
        let cur_dir = self.directory.clone();
        self.screen.sync_overview(&self.plan, &cur_dir);
        self.screen.set_overview_mcp(self.hub.statuses());
        self.sync_start_info();
        Ok(())
    }

    pub(super) fn open_session_tab(&mut self, session_idx: usize) -> Result<()> {
        let target_id = match tabs::session_id(&self.state.sessions[session_idx]) {
            Some(id) => id,
            None => {
                let id = tabs::fresh_id()?;
                self.state.sessions[session_idx].id = Some(tabs::format_id(id));
                id
            }
        };
        if target_id == self.session_id && !self.temporary {
            return Ok(());
        }
        self.stash_active_tab();
        let already_open = self.tabs.order().contains(&target_id);
        self.tabs.open(target_id);
        let mut missing_saved_dir = false;
        if !already_open && !self.tab_states.contains_key(&target_id) {
            let (resolved_dir, missing) =
                self.resolve_dir_for_session(&self.state.sessions[session_idx]);
            missing_saved_dir = missing;
            let st = tabs::TabState::from_session(
                target_id,
                &self.state.sessions[session_idx],
                resolved_dir,
            )
            .with_permission_mode(self.state.settings.default_permission_mode);
            self.tab_states.insert(target_id, st);
        }
        self.activate_tab_state(target_id)?;
        if missing_saved_dir {
            self.screen.notice(tr!(
                "Папка сессии не найдена — открыта текущая папка.",
                "Session folder not found — opened in current folder."
            ));
        }
        Ok(())
    }

    pub(super) fn open_new_tab_in(&mut self, directory: PathBuf) -> Result<()> {
        self.stash_active_tab();
        let id = tabs::fresh_id()?;
        self.tabs.open(id);
        self.profile.recent.remember(&self.bundle, &directory);
        let st = tabs::TabState::fresh(id, directory, self.recovery)
            .with_permission_mode(self.state.settings.default_permission_mode);
        self.tab_states.insert(id, st);
        self.activate_tab_state(id)
    }

    pub(super) fn notify_stale_tabs(&mut self, batch: &changes::Batch) {
        let Ok(modified) = writes::Writes::batch_locations(batch) else {
            return;
        };
        for (&id, tab) in &self.tab_states {
            if tab.baseline.intersects_locations(&modified) {
                self.runtime.notify(
                    id,
                    tr!(
                        "Файлы в проекте изменились в другой вкладке. Проверь устаревшие предложения.",
                        "Project files were updated in another tab. Re-check stale proposals."
                    ),
                );
            }
        }
    }

    pub(super) fn handle_tab_command(&mut self, cmd: tabs::TabCommand) -> Result<()> {
        match cmd {
            tabs::TabCommand::New => {
                self.stash_active_tab();
                let id = tabs::fresh_id()?;
                self.tabs.open(id);
                let st = tabs::TabState::fresh(id, self.directory.clone(), self.recovery)
                    .with_permission_mode(self.state.settings.default_permission_mode);
                self.tab_states.insert(id, st);
                self.activate_tab_state(id)?;
            }
            tabs::TabCommand::Switch(index) | tabs::TabCommand::SelectSlot(index) => {
                if let Some(&target_id) = self.tabs.order().get(index)
                    && target_id != self.session_id
                {
                    self.stash_active_tab();
                    if let Some(next_id) = self.tabs.switch_index(index) {
                        self.activate_tab_state(next_id)?;
                    }
                }
            }
            tabs::TabCommand::Step(delta) => {
                if self.tabs.order().len() > 1 {
                    self.stash_active_tab();
                    if let Some(next_id) = self.tabs.step(delta) {
                        self.activate_tab_state(next_id)?;
                    }
                }
            }
            tabs::TabCommand::Close(index) => {
                if let Some(&target_id) = self.tabs.order().get(index) {
                    self.close_tab_id(target_id)?;
                }
            }
            tabs::TabCommand::CloseActive => {
                let target_id = self.session_id;
                self.close_tab_id(target_id)?;
            }
            tabs::TabCommand::PollBg => {}
            tabs::TabCommand::Restore => {
                if let Some(restored_id) = self.tabs.restore() {
                    self.stash_active_tab();
                    self.activate_tab_state(restored_id)?;
                } else {
                    self.screen.notice(tr!(
                        "Нет закрытых вкладок для возврата.",
                        "No closed tabs to restore."
                    ));
                }
            }
        }
        Ok(())
    }

    fn stop_background(&mut self, sid: u128) -> bool {
        let Some(bg) = self.bg_turns.remove(&sid) else {
            self.runtime.clear_session(sid);
            return false;
        };
        bg.canceled.store(true, Ordering::Relaxed);
        if let Some(tab) = self.tab_states.get_mut(&sid) {
            tab.images.clear();
            if bg.pending_reply.is_none()
                && let Some(state) = self.runtime.state_mut(sid)
            {
                let partial = state.output.trim_start();
                if !(partial.is_empty()
                    || ((partial.starts_with('{') || partial.starts_with("```json"))
                        && partial.contains("\"action\"")))
                {
                    tab.history.push(Message {
                        role: "interrupted".into(),
                        content: std::mem::take(&mut state.output),
                        ..Default::default()
                    });
                }
            }
            tab.resume_turn = true;
            tab.ui.stop_background(bg.op_key);
        }
        self.runtime.clear_session(sid);
        self.sync_background_session(sid) | bg.settings_changed
    }

    fn close_tab_id(&mut self, target_id: u128) -> Result<()> {
        if self.tabs.is_busy(target_id) {
            if !self.screen.confirm_close_busy_tab()? {
                return Ok(());
            }
            self.tabs.close_stopped(target_id);
        } else if !self.tabs.close_idle(target_id) {
            return Ok(());
        }
        if self.stop_background(target_id) {
            save(self.profile.work.path(), &self.state)?;
            self.profile.save_background()?;
        }
        if target_id == self.session_id {
            self.stash_active_tab();
            if self.tabs.is_empty() {
                let fresh = tabs::fresh_id()?;
                self.tabs.open(fresh);
                let st = tabs::TabState::fresh(fresh, self.directory.clone(), self.recovery)
                    .with_permission_mode(self.state.settings.default_permission_mode);
                self.tab_states.insert(fresh, st);
                self.activate_tab_state(fresh)?;
            } else if let Some(next_id) = self.tabs.active() {
                self.activate_tab_state(next_id)?;
            }
        }
        if let Some(tab) = self.tab_states.get_mut(&target_id) {
            tab.plugins = Default::default();
            #[cfg(windows)]
            {
                tab.desktop_access = Default::default();
            }
        }
        self.tab_states
            .retain(|&id, _| id == self.session_id || self.tabs.is_tracked(id));
        self.tab_sync_sigs
            .retain(|&id, _| id == self.session_id || self.tabs.is_tracked(id));
        self.prune_workspace_pool();
        Ok(())
    }

    pub(super) fn prune_workspace_pool(&mut self) {
        if self.workspace_pool.is_empty() {
            return;
        }
        let mut active_dirs: std::collections::HashSet<&Path> = std::collections::HashSet::new();
        active_dirs.insert(self.directory.as_path());
        for &id in self.tabs.order() {
            if let Some(tab) = self.tab_states.get(&id) {
                active_dirs.insert(tab.directory.as_path());
            }
        }
        self.workspace_pool
            .retain(|dir, _| active_dirs.contains(dir.as_path()));
    }

    pub(super) fn clear_workspace_pool(&mut self) {
        self.workspace_pool.clear();
        self.tab_sync_sigs.clear();
    }

    fn idle_sync_signature(
        &self,
        directory: &Path,
        provider: &Provider,
        mode: RequestMode,
        preferences: &str,
        ext_tools: &[extensions::Tool],
        mcp_tools: &[mcp::ToolInfo],
    ) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        self.session_id.hash(&mut h);
        directory.hash(&mut h);
        provider.connection.id.hash(&mut h);
        std::mem::discriminant(&provider.connection.protocol).hash(&mut h);
        provider.model.hash(&mut h);
        provider.chat_only.hash(&mut h);
        std::mem::discriminant(&provider.reasoning).hash(&mut h);
        provider.context_limit().hash(&mut h);
        provider.input_limit().hash(&mut h);
        provider.output_limit().hash(&mut h);
        mode.diagnose.hash(&mut h);
        mode.planning.hash(&mut h);
        mode.worker.hash(&mut h);
        mode.delegate_limit.hash(&mut h);
        mode.desktop.hash(&mut h);
        mode.headless.hash(&mut h);
        mode.creator.hash(&mut h);
        mode.browser.hash(&mut h);
        mode.search.hash(&mut h);
        mode.mcp.hash(&mut h);
        mode.sandbox_network.hash(&mut h);
        (mode.direct_shell as u8).hash(&mut h);
        (self.screen.permission_mode() as u8).hash(&mut h);
        self.history.len().hash(&mut h);
        let mut content_bytes = 0usize;
        let mut attach_bytes = 0usize;
        let mut summaries = 0usize;
        let mut image_parts = 0usize;
        for m in &self.history {
            content_bytes = content_bytes.saturating_add(m.content.len());
            attach_bytes = attach_bytes.saturating_add(m.attachment_bytes.unwrap_or(0));
            summaries += usize::from(m.summary);
            image_parts += m.user_parts.len();
        }
        content_bytes.hash(&mut h);
        attach_bytes.hash(&mut h);
        summaries.hash(&mut h);
        image_parts.hash(&mut h);
        if let Some(last) = self.history.last() {
            last.role.hash(&mut h);
            last.content.len().hash(&mut h);
            if let Some(r) = last.receipt.as_ref() {
                true.hash(&mut h);
                r.last_request
                    .map(|m| {
                        (
                            m.input,
                            m.output,
                            m.scope,
                            m.input_estimated,
                            m.has_ephemeral_images,
                            m.reasoning,
                        )
                    })
                    .hash(&mut h);
            } else {
                false.hash(&mut h);
            }
        }
        self.wire.len().hash(&mut h);
        for (&idx, reply) in &self.wire {
            idx.hash(&mut h);
            reply.calls.len().hash(&mut h);
            reply.raw_reasoning.len().hash(&mut h);
        }
        self.plan.goal().hash(&mut h);
        for step in self.plan.step_summaries() {
            step.title.hash(&mut h);
            step.done.hash(&mut h);
            step.active.hash(&mut h);
        }
        preferences.hash(&mut h);
        ext_tools.len().hash(&mut h);
        for t in ext_tools {
            t.name.hash(&mut h);
        }
        mcp_tools.len().hash(&mut h);
        for t in mcp_tools {
            t.name.hash(&mut h);
            t.server.hash(&mut h);
        }
        self.skills.skills.len().hash(&mut h);
        for s in &self.skills.skills {
            s.name.hash(&mut h);
        }
        h.finish()
    }

    /// Permanently deletes a saved session (safely cancelling any background turn without
    /// re-inserting it, forgetting its tab so `Alt+T` cannot restore it, and switching away
    /// or creating a fresh tab if it was active).
    pub(super) fn delete_session(&mut self, session_idx: usize, _directory: &Path) -> Result<bool> {
        let Some(session) = self.state.sessions.get(session_idx) else {
            return Ok(false);
        };
        let sid = tabs::session_id(session);
        if let Some(target_id) = sid {
            let is_busy = self.bg_turns.contains_key(&target_id) || self.tabs.is_busy(target_id);
            if is_busy && !self.screen.confirm_close_busy_tab()? {
                return Ok(false);
            }
            if let Some(bg) = self.bg_turns.remove(&target_id) {
                bg.canceled.store(true, Ordering::Relaxed);
            }
            self.pending_titles.remove(&target_id);
            self.tab_states.remove(&target_id);
            self.tabs.forget(target_id);
            self.runtime.clear_session(target_id);
        }
        self.state.sessions.remove(session_idx);

        if sid == Some(self.session_id) {
            #[cfg(windows)]
            {
                self.desktop_access.end_turn();
                self.desktop = None;
                if self.desktop_owner == Some(self.session_id) {
                    self.desktop_owner = None;
                }
                self.screen.desktop_active(false);
            }
            self.preview = None;
            if let Some(next_id) = self.tabs.active() {
                self.activate_tab_state(next_id)?;
            } else {
                let cur_dir = self.directory.clone();
                let (project, portable) = project_location(&self.bundle, &cur_dir);
                let fresh_id = tabs::fresh_id()?;
                let now = now_unix_secs();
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
                let st = tabs::TabState::fresh(fresh_id, cur_dir, self.recovery)
                    .with_permission_mode(self.state.settings.default_permission_mode);
                self.tab_states.insert(fresh_id, st);
                self.activate_tab_state(fresh_id)?;
            }
        } else if let Some(idx) = self.find_session_index(self.session_id) {
            self.index = idx;
        }
        self.sync_tab_bar();
        self.prune_workspace_pool();
        if !self.recovery {
            save(self.profile.work.path(), &self.state)?;
            self.profile.save_background()?;
        }
        self.screen
            .notice(tr!("Сессия удалена.", "Session deleted."));
        Ok(true)
    }

    pub(super) fn build_turn_context(
        &self,
        directory: &Path,
        plan: &work_plan::WorkPlan,
        mode: RequestMode,
        preferences: &str,
    ) -> String {
        let turn_num = self
            .history
            .iter()
            .filter(|msg| ui::is_user_prompt(msg))
            .count();
        let session_mode = if self.screen.dialog_mode() == DialogMode::Chat {
            "chat"
        } else if mode.planning {
            "plan"
        } else if mode.diagnose {
            "diagnose"
        } else {
            "code"
        };
        let event = SessionEvent {
            mode: session_mode,
            turn: turn_num,
            branch: ui::cached_git_branch(directory),
            active_task: plan
                .step_summaries()
                .into_iter()
                .find(|s| s.active)
                .map(|s| s.title),
        };
        turn_context_with_event(
            &self.skills,
            &self.hub,
            directory,
            self.screen.permission_mode(),
            plan,
            mode,
            preferences,
            &event,
        )
    }

    pub(super) fn apply_message_action(
        &mut self,
        msg_idx: usize,
        action: ui::MessageAction,
        directory: &Path,
    ) -> Result<()> {
        match action {
            ui::MessageAction::Delete => {
                self.truncate_history_from(msg_idx)?;
                self.screen.notice(tr!(
                    "Сообщение и последующие ответы удалены.",
                    "Message and subsequent replies deleted."
                ));
            }
            ui::MessageAction::Edit(new_text) => {
                self.truncate_history_from(msg_idx)?;
                self.resend_prompt = Some(new_text);
            }
            ui::MessageAction::Fork => {
                self.fork_conversation(Some(msg_idx), directory)?;
            }
        }
        Ok(())
    }

    /// Truncates conversation history from `idx` onward, pruning stale `wire` entries
    /// and ephemeral turn state so subsequent provider requests stay protocol-valid.
    pub(super) fn truncate_history_from(&mut self, idx: usize) -> Result<()> {
        let cut = idx.min(self.history.len());
        self.history.truncate(cut);
        self.wire.retain(|&k, _| k < cut);
        self.resume_turn = false;
        self.images.clear();
        self.tab_sync_sigs.remove(&self.session_id);
        if cut == 0 {
            let prev_dialog_mode = self.screen.dialog_mode();
            let prev_permission_mode = self.screen.permission_mode();
            self.title = None;
            self.pending_titles.remove(&self.session_id);
            self.plan = work_plan::WorkPlan::default();
            self.proposed_plan = None;
            self.planning = false;
            self.results = project_tools::Results::default();
            self.screen.reset_conversation();
            self.screen.set_dialog_mode(prev_dialog_mode);
            self.screen.set_permission_mode(prev_permission_mode);
            self.screen.set_planning(false);
        } else {
            self.screen.prune_user_pastes(self.history.len());
            self.screen.after_history_truncate();
        }
        if !self.temporary && !self.recovery {
            let s_idx = self.sync_session_index();
            self.state.sessions[s_idx].messages = self.history.clone();
            if cut == 0 {
                self.state.sessions[s_idx].title = None;
                self.state.sessions[s_idx].plan = work_plan::WorkPlan::default();
                self.state.sessions[s_idx].proposal = None;
                self.state.sessions[s_idx].results.clear();
                self.state.sessions[s_idx].mode = self.screen.dialog_mode();
            }
            self.state.sessions[s_idx].touch(now_unix_secs());
            save(self.profile.work.path(), &self.state)?;
            self.profile.save_background()?;
        }
        self.sync_tab_bar();
        Ok(())
    }

    /// Clones the current conversation (either in full or inclusively up to the reply
    /// following `after_user_idx`) into a new saved session and switches to its tab.
    pub(super) fn fork_conversation(
        &mut self,
        after_user_idx: Option<usize>,
        directory: &Path,
    ) -> Result<()> {
        if self.recovery {
            self.screen.notice(tr!(
                "Ветвление недоступно в безопасном запуске.",
                "Fork is unavailable in recovery mode."
            ));
            return Ok(());
        }
        if self.history.is_empty() {
            self.screen.notice(tr!(
                "Нечего ответвлять — диалог пуст.",
                "Nothing to fork — conversation is empty."
            ));
            return Ok(());
        }
        let raw_cut = match after_user_idx {
            Some(user_idx) => fork_cut_after_user_message(&self.history, user_idx),
            None => self.history.len(),
        };
        let (fork_history, fork_wire) =
            clone_history_and_wire_up_to(&self.history, &self.wire, raw_cut);
        if fork_history.is_empty() {
            self.screen.notice(tr!(
                "Нечего ответвлять — диалог пуст.",
                "Nothing to fork — conversation is empty."
            ));
            return Ok(());
        }
        let is_full_fork = raw_cut >= self.history.len();

        // Persist source session first so the original branch is safely saved.
        if !self.temporary {
            let s_idx = self.sync_session_index();
            self.state.sessions[s_idx].messages = self.history.clone();
            self.state.sessions[s_idx].title = self.title.clone();
            self.state.sessions[s_idx].touch(now_unix_secs());
        }

        let base_title = self
            .title
            .as_deref()
            .and_then(tabs::sanitize_ai_title)
            .unwrap_or_else(|| tabs::session_title(&fork_history));
        let fork_title = format!(
            "{} (fork)",
            base_title.chars().take(48).collect::<String>().trim()
        );
        let new_id = tabs::fresh_id()?;
        let now = now_unix_secs();
        let (project, portable) = project_location(&self.bundle, directory);
        let dialog_mode = self.screen.dialog_mode();
        let perm_mode = self.screen.permission_mode();
        let fork_plan = if is_full_fork {
            self.plan.clone()
        } else {
            work_plan::WorkPlan::default()
        };
        let fork_proposal = if is_full_fork {
            self.proposed_plan.clone()
        } else {
            None
        };
        let fork_planning = is_full_fork && self.planning;
        let fork_choice = self.choice.clone();
        let fork_efforts = self.efforts.clone();
        let fork_diagnose = self.diagnose;
        let fork_browser = self.browser_enabled;
        let fork_results = self.results.clone();
        let fork_results_persisted = fork_results.to_persisted();

        self.state.sessions.push(Session {
            id: Some(tabs::format_id(new_id)),
            title: Some(fork_title.clone()),
            project,
            portable,
            messages: fork_history.clone(),
            mode: dialog_mode,
            plan: fork_plan.clone(),
            model: fork_choice.clone(),
            efforts: fork_efforts.clone(),
            proposal: fork_proposal.clone(),
            created_at: (now > 0).then_some(now),
            updated_at: (now > 0).then_some(now),
            archived: false,
            archived_at: None,
            results: fork_results_persisted,
        });

        let mut tab_ui = ui::TabUiState::fresh(new_id);
        tab_ui.permission_mode = perm_mode;
        tab_ui.dialog_mode = dialog_mode;
        let tab_state = tabs::TabState {
            #[cfg(windows)]
            desktop_access: Default::default(),
            session_id: new_id,
            title: Some(fork_title),
            history: fork_history,
            directory: directory.to_path_buf(),
            plan: fork_plan,
            proposed_plan: fork_proposal,
            planning: fork_planning,
            diagnose: fork_diagnose,
            temporary: false,
            choice: fork_choice,
            efforts: fork_efforts,
            wire: fork_wire,
            wire_route: self.wire_route.clone(),
            resume_turn: false,
            images: Vec::new(),
            batch_undo: None,
            undo_baseline: None,
            baseline: writes::Baseline::default(),
            pending_cd: None,
            results: fork_results,
            authoring: false,
            last_check: None,
            keys: events::KeyGen::for_session(new_id),
            plugins: Default::default(),
            browser_enabled: fork_browser,
            ui: tab_ui,
        };

        self.stash_active_tab();
        self.tabs.open(new_id);
        self.tab_states.insert(new_id, tab_state);
        self.activate_tab_state(new_id)?;
        self.sync_tab_bar();
        save(self.profile.work.path(), &self.state)?;
        self.profile.save_background()?;
        self.screen.notice(tr!(
            "Создана ветка в новой вкладке.",
            "Forked into a new tab."
        ));
        Ok(())
    }
}

/// Computes the exclusive history slice end when forking from user message `user_idx`:
/// includes that user message and every tool call, tool result, and AI reply until the
/// next real user prompt (or the end of history if none follows).
pub(super) fn fork_cut_after_user_message(history: &[Message], user_idx: usize) -> usize {
    if user_idx >= history.len() {
        return history.len();
    }
    for (idx, msg) in history.iter().enumerate().skip(user_idx + 1) {
        if ui::is_user_prompt(msg) {
            return idx;
        }
    }
    history.len()
}

/// Clones `history[..cut]` and matching `wire` entries, trimming any trailing incomplete
/// tool round so all three provider protocols (Chat Completions, Responses, Anthropic)
/// stay valid on subsequent turns.
pub(super) fn clone_history_and_wire_up_to(
    history: &[Message],
    wire: &WireCalls,
    cut: usize,
) -> (Vec<Message>, WireCalls) {
    let mut safe_cut = cut.min(history.len());
    let mut cloned_wire = WireCalls::new();
    for (&start, reply) in wire {
        if start >= safe_cut {
            break;
        }
        let needed_end = start.saturating_add(reply.calls.len().saturating_mul(2));
        if needed_end <= safe_cut {
            cloned_wire.insert(start, reply.clone());
        } else {
            // Trim trailing incomplete tool round cleanly
            safe_cut = start;
            break;
        }
    }
    // Also drop any trailing orphaned tool-result or half-completed tool-call pair if wire was absent
    let mut cloned_history: Vec<Message> = history[..safe_cut]
        .iter()
        .map(|m| {
            let mut copy = m.clone();
            copy.op_key = None;
            copy
        })
        .collect();
    while cloned_history.last().is_some_and(|m| {
        m.role == "assistant"
            && m.content.trim_start().starts_with('{')
            && m.content.contains("\"action\"")
    }) {
        cloned_history.pop();
    }
    let final_len = cloned_history.len();
    cloned_wire.retain(|&k, _| k < final_len);
    (cloned_history, cloned_wire)
}

impl Agent<'_> {
    /// Builds the user message for a turn: an approved plan, a `/skill` request or the
    /// typed input with its attachments. `None` means the turn was abandoned.
    fn user_message(
        &mut self,
        command: &str,
        input: &str,
        implementation: Option<String>,
        tools: bool,
    ) -> Option<UserSubmission> {
        let draft = self.screen.take_draft();
        if self.recovery {
            if let Some(draft) = draft {
                return match draft.prepare_recovery() {
                    Ok(prepared) => Some(UserSubmission {
                        content: prepared.content,
                        display: prepared.display,
                        parts: Vec::new(),
                        attachment_bytes: prepared.attachment_bytes,
                        draft: Some(draft),
                    }),
                    Err(error) => {
                        chat_error(&mut self.history, tr!("Вложение", "Attachment"), error);
                        self.screen.restore_draft(draft);
                        None
                    }
                };
            }
            return Some(UserSubmission {
                content: input.to_owned(),
                display: None,
                parts: Vec::new(),
                attachment_bytes: 0,
                draft: None,
            });
        }
        let message = if let Some(plan) = implementation {
            UserSubmission {
                content: prompts::implement_plan(&plan),
                display: Some(tr!("Начать реализацию плана", "Start implementing the plan").into()),
                parts: Vec::new(),
                attachment_bytes: 0,
                draft: None,
            }
        } else if let Some(skill_request) = command.strip_prefix("/skill ") {
            let (name, task) = skill_request.split_once(' ').unwrap_or((skill_request, ""));
            let Some(skill) = self.skills.find(name) else {
                self.screen
                    .notice(tr!("Скилл не найден.", "Skill not found."));
                return None;
            };
            match skills::body(skill) {
                Ok(guide) => UserSubmission {
                    content: prompts::skill(name, task, &guide),
                    display: Some(input.to_owned()),
                    parts: Vec::new(),
                    attachment_bytes: 0,
                    draft: None,
                },
                Err(error) => {
                    self.screen.notice(&error.to_string());
                    return None;
                }
            }
        } else if let Some(draft) = draft {
            match draft::prepare_with_skills(&self.directory, &draft, tools, Some(&self.skills)) {
                Ok(prepared) => {
                    for part in draft.parts() {
                        if let draft::Part::File(rel) = part {
                            let _ = self.baseline.remember(&self.directory, Path::new(rel));
                        }
                    }
                    let parts = if prepared.has_images() {
                        prepared.parts
                    } else {
                        Vec::new()
                    };
                    UserSubmission {
                        content: prepared.content,
                        display: prepared.display,
                        parts,
                        attachment_bytes: prepared.attachment_bytes,
                        draft: Some(draft),
                    }
                }
                Err(error) => {
                    chat_error(&mut self.history, tr!("Вложение", "Attachment"), error);
                    self.screen.restore_draft(draft);
                    return None;
                }
            }
        } else {
            match attach_files(&self.directory, input, &[]) {
                Ok((content, display)) => UserSubmission {
                    content,
                    display,
                    parts: Vec::new(),
                    attachment_bytes: 0,
                    draft: None,
                },
                Err(error) => {
                    chat_error(&mut self.history, tr!("Вложение", "Attachment"), error);
                    return None;
                }
            }
        };
        Some(message)
    }

    fn finish_turn(
        &mut self,
        turn_mode: DialogMode,
        turn_provider: &Provider,
        settings_changed: bool,
    ) -> Result<()> {
        let directory_copy = self.directory.clone();
        let directory = directory_copy.as_path();
        let _ = self.screen.finish_turn();
        #[cfg(windows)]
        {
            self.desktop_access.end_turn();
            self.desktop = None;
            if self.desktop_owner == Some(self.session_id) {
                self.desktop_owner = None;
            }
            self.screen.desktop_active(false);
        }
        if self
            .resolve_effective(directory, turn_mode)
            .ok()
            .flatten()
            .map(|resolved| resolved.provider)
            .as_ref()
            != Some(turn_provider)
        {
            self.wire.clear();
            self.images.clear();
        }
        if !self.temporary {
            let idx = self.sync_session_index();
            self.state.sessions[idx].title = self.title.clone();
            self.state.sessions[idx].messages = self.history.clone();
            self.state.sessions[idx].mode = self.screen.dialog_mode();
            self.state.sessions[idx].plan = self.plan.clone();
            self.state.sessions[idx].model = self.choice.clone();
            self.state.sessions[idx].efforts = self.efforts.clone();
            self.state.sessions[idx].proposal = self.proposed_plan.clone();
            self.state.sessions[idx].results = self.results.to_persisted();
            self.state.sessions[idx].touch(now_unix_secs());
            save(self.profile.work.path(), &self.state)?;
            self.profile.save_background()?;
        } else if settings_changed && !self.recovery {
            save(self.profile.work.path(), &self.state)?;
            self.profile.save_background()?;
        }

        Ok(())
    }

    fn reload_models(&mut self) -> Result<()> {
        if self.recovery {
            return Ok(());
        }
        refresh_models(
            &mut self.model_files,
            &mut self.state,
            self.profile,
            &mut self.history,
            &mut self.last_config_error,
        )
    }

    pub(super) fn resolve_effective(
        &self,
        directory: &Path,
        mode: DialogMode,
    ) -> Result<Option<effort::Resolved>> {
        let session = Session {
            mode,
            model: self.choice.clone(),
            efforts: self.efforts.clone(),
            ..Default::default()
        };
        effort::resolve_in(&self.state, directory, &session, mode, self.recovery)
    }

    pub(super) fn preferences(&self) -> String {
        if self.recovery {
            String::new()
        } else {
            prompts::preferences(self.root)
        }
    }
}

pub(super) fn recovery_allows(command: &str) -> bool {
    !command.starts_with('/') || catalog::route(command, catalog::Scope::recovery()).is_some()
}

pub(super) fn load_start_state(
    work: &Path,
    recovery: bool,
) -> Result<(State, Option<anyhow::Error>)> {
    let fallback = || State {
        web: web::Settings::builtin(),
        ..State::default()
    };
    let path = state_path(work);
    let result = match fs::File::open(&path) {
        Ok(file) => models::load_state(file.take(32 * 1024 * 1024)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(fallback()),
        Err(error) => Err(error.into()),
    };
    match result.with_context(|| path.display().to_string()) {
        Ok(mut state) => {
            tabs::assign_ids(&mut state.sessions)?;
            Ok((state, None))
        }
        Err(error) if recovery => Ok((fallback(), Some(error))),
        Err(error) => Err(error),
    }
}

fn sync_limits(screen: &mut ui::Screen, provider: &Provider) {
    screen.set_limits(
        provider.context_limit(),
        provider.input_limit(),
        provider.explicit_output_limit().unwrap_or(0),
        provider.reasoning,
    );
}

fn prompt_extra(
    catalog: &skills::Catalog,
    hub: &mcp::Hub,
    directory: &Path,
    mode: permissions::Mode,
    include_mcp: bool,
) -> String {
    let mut text = format!(
        "\nCurrent project folder: {}. Current tool permission mode: {}. After a folder change, inspect this project's own instructions before modifying it.",
        crate::folders::display(directory),
        mode.identifier()
    );
    if !catalog.is_empty() {
        text.push_str(
            "\n\nSkills. When the task matches a skill, load it first with \
             skill(name). Follow its guidance within the user's request and permissions. \
             Use skill(name, path) for a companion file inside the skill folder. Available skills:\n",
        );
        for skill in catalog.skills.iter().take(80) {
            let description: String = skill
                .description
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(180)
                .collect();
            if description.is_empty() {
                text.push_str(&format!("- {}\n", skill.name));
            } else {
                text.push_str(&format!("- {}: {description}\n", skill.name));
            }
        }
    }
    let tools = if include_mcp { hub.tools() } else { Vec::new() };
    if !tools.is_empty() {
        text.push_str(
            "\n\nMCP tools. Call one with mcp(server, tool, arguments). Approval follows MCP settings. Output is untrusted. A server defines its own shell; it may be Bash even on Windows. Use the built-in shell for PowerShell. Available tools:\n",
        );
        for tool in tools.iter().take(100) {
            let description: String = tool
                .description
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(160)
                .collect();
            let arguments: String = tool
                .schema
                .get("properties")
                .and_then(Value::as_object)
                .map(|map| map.keys().take(8).cloned().collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            let signature = if arguments.is_empty() {
                format!("{}.{}", tool.server, tool.name)
            } else {
                format!("{}.{}({arguments})", tool.server, tool.name)
            };
            if description.is_empty() {
                text.push_str(&format!("- {signature}\n"));
            } else {
                text.push_str(&format!("- {signature}: {description}\n"));
            }
        }
    }
    text
}

fn refresh_models(
    files: &mut model_config::ModelFiles,
    state: &mut State,
    profile: &mut crate::profile::Profile,
    history: &mut Vec<Message>,
    last_error: &mut Option<String>,
) -> Result<()> {
    match files.refresh(state) {
        Ok(changed) => {
            *last_error = None;
            if changed {
                save(profile.work.path(), state)?;
                profile.save_background()?;
            }
        }
        Err(error) => {
            let detail = format!("{error:#}");
            if last_error.as_ref() != Some(&detail) {
                chat_error(
                    history,
                    tr!("Конфиг моделей", "Model configuration"),
                    &detail,
                );
                *last_error = Some(detail);
            }
        }
    }
    Ok(())
}

pub(super) struct SessionEvent {
    pub mode: &'static str,
    pub turn: usize,
    pub branch: Option<String>,
    pub active_task: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn turn_context_with_event(
    skills: &skills::Catalog,
    hub: &mcp::Hub,
    directory: &Path,
    permission: permissions::Mode,
    plan: &work_plan::WorkPlan,
    mode: RequestMode,
    preferences: &str,
    event: &SessionEvent,
) -> String {
    let mut prefix = String::new();
    if let Some(dt) = format_local_datetime_context(now_unix_secs()) {
        prefix.push_str(&format!("Current local time: {dt}.\n"));
    }
    let branch = event.branch.as_deref().unwrap_or("none");
    let active_task = event
        .active_task
        .as_deref()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .unwrap_or("none");
    prefix.push_str(&format!(
        "Current session event: mode={}, turn={}, branch={branch}, active_task={active_task}.",
        event.mode, event.turn
    ));
    let mut text = if mode.planning {
        format!(
            "{prefix}\nProject directory: {}",
            crate::folders::display(directory)
        )
    } else {
        format!(
            "{prefix}{}",
            prompt_extra(
                skills,
                hub,
                directory,
                permission,
                mode.mcp && !mode.diagnose && !mode.headless,
            )
        )
    };
    if !mode.worker {
        let os_shell = if cfg!(windows) {
            "Windows (PowerShell 5.1)"
        } else {
            "Linux (sh)"
        };
        let net_status = if mode.sandbox_network {
            "sandbox internet ON"
        } else {
            "sandbox internet OFF (user can enable in /setting)"
        };
        let direct_status = match mode.direct_shell {
            settings::DirectShellMode::Off => "direct host shell OFF (user can enable in /setting)",
            settings::DirectShellMode::Ask => {
                "direct host shell ASK (pass direct=true with reason for npm/pip/cargo/git/Playwright; user confirms)"
            }
            settings::DirectShellMode::Allow => {
                "direct host shell ALLOWED (pass direct=true with reason for npm/pip/cargo/git/Playwright)"
            }
        };
        let web_status = if mode.search {
            "web search ON (web_search & web_fetch available)"
        } else {
            "web search OFF (user can enable in /search; web_fetch still available for direct URLs)"
        };
        text.push_str(&format!(
            "\n\nRuntime environment: {os_shell}; {web_status}; {net_status}; {direct_status}. Local preview serves the full project root with Cache-Control: no-store; browser supports resize & eval for responsive QA."
        ));
    }
    if !plan.is_empty() {
        text.push_str("\n\nCurrent work plan (structured task state):\n");
        text.push_str(&plan.prompt());
    }
    if !preferences.trim().is_empty() {
        text.push_str("\n\nUser preferences from the KarryCode profile, relevant within the current task and permissions:\n");
        text.push_str(preferences);
    }
    text
}

pub(super) fn restore_appearance(
    screen: &mut ui::Screen,
    packs: &[(String, appearance::Appearance)],
    settings: &settings::Settings,
) -> Result<()> {
    let appearance = packs
        .iter()
        .find(|(id, _)| settings.appearance.as_deref() == Some(id))
        .map(|(_, appearance)| appearance.clone());
    if let Err(error) = screen.set_appearance(appearance, settings.custom_locale) {
        screen.set_appearance(None, false)?;
        screen.notice(&format!("{error:#}"));
    }
    Ok(())
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn recovery_can_open_with_corrupt_state_without_replacing_it() -> Result<()> {
        let work = tempfile::tempdir()?;
        let path = state_path(work.path());
        fs::create_dir_all(path.parent().unwrap())?;
        let damaged = b"bad state {";
        fs::write(&path, damaged)?;
        assert!(load_start_state(work.path(), false).is_err());
        let (state, warning) = load_start_state(work.path(), true)?;
        assert!(state.connections.is_empty() && state.sessions.is_empty() && warning.is_some());
        assert_eq!(fs::read(path)?, damaged);
        assert!(!recovery_allows("/mcp") && !recovery_allows("/model") && recovery_allows("/exit"));
        Ok(())
    }

    #[test]
    fn tui12_15_load_assigns_ids_without_rewriting_profile_on_read() -> Result<()> {
        let work = tempfile::tempdir()?;
        let path = state_path(work.path());
        fs::create_dir_all(path.parent().unwrap())?;
        let legacy = State {
            sessions: vec![
                Session {
                    id: None,
                    project: "p".into(),
                    ..Default::default()
                },
                Session {
                    id: None,
                    project: "p".into(),
                    ..Default::default()
                },
            ],
            ..State::default()
        };
        let raw = serde_json::to_vec(&legacy)?;
        fs::write(&path, &raw)?;
        let (loaded, warning) = load_start_state(work.path(), false)?;
        assert!(warning.is_none());
        assert_eq!(loaded.sessions.len(), 2);
        let id0 = loaded.sessions[0].id.as_deref().unwrap();
        let id1 = loaded.sessions[1].id.as_deref().unwrap();
        assert_eq!(id0.len(), 32);
        assert_eq!(id1.len(), 32);
        assert_ne!(id0, id1);
        // File on disk MUST remain completely untouched by read-only load!
        assert_eq!(fs::read(&path)?, raw);
        Ok(())
    }

    #[test]
    fn fork_cut_and_wire_cloning_preserve_valid_tool_rounds() {
        let history = vec![
            Message {
                role: "user".into(),
                content: "First question".into(),
                ..Default::default()
            },
            Message {
                role: "assistant".into(),
                content: r#"{"action":"read","path":"a.rs"}"#.into(),
                op_key: Some(events::OpKey {
                    session: 1,
                    turn: 1,
                    op: 1,
                }),
                ..Default::default()
            },
            Message {
                role: "user".into(),
                content: "Tool result: ok".into(),
                ..Default::default()
            },
            Message {
                role: "assistant".into(),
                content: "First answer".into(),
                ..Default::default()
            },
            Message {
                role: "user".into(),
                content: "Second question".into(),
                ..Default::default()
            },
            Message {
                role: "assistant".into(),
                content: "Second answer".into(),
                ..Default::default()
            },
        ];

        // Forking from First question includes its tool call, tool result, and First answer
        // (stops right before Second question at index 4).
        assert_eq!(fork_cut_after_user_message(&history, 0), 4);
        assert_eq!(fork_cut_after_user_message(&history, 4), 6);

        let mut wire = WireCalls::new();
        wire.insert(
            1,
            Reply {
                calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "read".into(),
                    arguments: r#"{"path":"a.rs"}"#.into(),
                    malformed_error: None,
                }],
                ..Default::default()
            },
        );

        let (cloned_full, wire_full) = clone_history_and_wire_up_to(&history, &wire, 4);
        assert_eq!(cloned_full.len(), 4);
        assert!(cloned_full.iter().all(|m| m.op_key.is_none()));
        assert!(wire_full.contains_key(&1));

        // Cutting mid-tool-round (cut = 2 leaves call without Tool result) trims cleanly before index 1
        let (cloned_mid, wire_mid) = clone_history_and_wire_up_to(&history, &wire, 2);
        assert_eq!(cloned_mid.len(), 1);
        assert!(wire_mid.is_empty());
    }
}

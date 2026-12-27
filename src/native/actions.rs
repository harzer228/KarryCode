use super::agent::{Agent, restore_appearance};
use super::commands::{LiveSessionOutcome, run_web_search};
use super::files::{list_files, search_project};
use super::*;
pub(super) fn validated_tool_root(
    action: &Value,
    mode: RequestMode,
    permissions: permissions::Mode,
    directory: &Path,
    installed_tools: &[extensions::Tool],
) -> Result<PathBuf> {
    if let Some(error) = tools::unknown(action) {
        return Err(error);
    }
    ensure!(
        !mode.planning || permissions::plan_allows_action(action),
        tr!(
            "Действие недоступно в /plan.",
            "Action unavailable in /plan."
        )
    );
    let name = field(action, "action");
    ensure!(
        tools::actions(mode).contains(&name)
            || installed_tools.iter().any(|tool| tool.name == name),
        tr!(
            "Инструмент недоступен в этом режиме.",
            "Tool unavailable in this mode."
        )
    );
    permissions::tool_root(permissions, directory, action)
}

pub(super) fn project_read(
    directory: &Path,
    action: &Value,
    baseline: &mut writes::Baseline,
    results: &mut project_tools::Results,
) -> Result<String> {
    match field(action, "action") {
        "read" => {
            let text = project_tools::read(directory, action)?;
            let _ = baseline.remember(directory, Path::new(field(action, "path")));
            Ok(text)
        }
        "read_many" => {
            let text = project_tools::read_many(directory, action)?;
            if let Some(files) = action["files"].as_array() {
                for file in files {
                    let rel = field(file, "path");
                    if !rel.is_empty() {
                        let _ = baseline.remember(directory, Path::new(rel));
                    }
                }
            }
            Ok(text)
        }
        "read_tool_result" => results.read(action),
        _ => bail!("Expected a project read"),
    }
}

#[derive(Debug)]
pub(super) struct TurnStopped;

pub(super) const RETRY_HINT: &str =
    "\nThe same failure recurred. Inspect its cause and change approach before retrying.";

fn record_tool_failure(
    errors: &mut Vec<String>,
    repeated_failure: &mut Option<(String, String, u8)>,
    name: &str,
    detail: &str,
) -> String {
    if !errors.iter().any(|error| error == detail) {
        errors.push(detail.to_owned());
    }
    if let Some((previous, error, count)) = repeated_failure.as_mut()
        && previous == name
        && error == detail
    {
        *count = count.saturating_add(1);
        format!("{detail}{RETRY_HINT}")
    } else {
        *repeated_failure = Some((name.into(), detail.into(), 1));
        detail.into()
    }
}

impl std::fmt::Display for TurnStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr!(
            "Ход остановлен пользователем.",
            "Turn stopped by user."
        ))
    }
}

impl std::error::Error for TurnStopped {}

/// A question may yield to another tab halfway through a multi-call reply.
/// Entries before 'next' have already run, including any writes.
pub(super) struct RoundProgress {
    first: usize,
    next: usize,
    call_pushed: bool,
    events: Vec<Message>,
    errors: Vec<String>,
    settings_changed: bool,
}

pub(super) enum RoundOutcome {
    Done { canceled: bool, changed: bool },
    Switch(tabs::TabCommand, Box<(Reply, RoundProgress)>),
}

pub(super) struct ToolRound<'a> {
    pub answer: Reply,
    pub progress: Option<RoundProgress>,
    pub native: bool,
    pub reasoning: Option<String>,
    pub public_summary: Option<String>,
    pub directory: &'a Path,
    pub label: &'a str,
    pub turn_provider: &'a Provider,
    pub mode: RequestMode,
    pub installed_tools: &'a [extensions::Tool],
    pub draft: &'a mut work_plan::WorkPlan,
    pub repeated_failure: &'a mut Option<(String, String, u8)>,
}

impl Agent<'_> {
    pub(super) fn tool_round(&mut self, round: ToolRound<'_>) -> Result<RoundOutcome> {
        let ToolRound {
            answer,
            progress,
            native,
            mut reasoning,
            mut public_summary,
            directory,
            label,
            turn_provider,
            mode,
            installed_tools,
            draft,
            repeated_failure,
        } = round;
        let chat_only = turn_provider.chat_only;
        let vision = turn_provider.vision;
        let resuming = progress.is_some();
        let RoundProgress {
            first,
            next,
            call_pushed,
            mut events,
            mut errors,
            mut settings_changed,
        } = progress.unwrap_or_else(|| RoundProgress {
            first: self.history.len(),
            next: 0,
            call_pushed: false,
            events: Vec::new(),
            errors: Vec::new(),
            settings_changed: false,
        });
        let actions: Vec<_> = if native {
            answer
                .calls
                .iter()
                .map(|call| {
                    let action = parse_action(&call.arguments).unwrap_or_else(|| {
                        let fallback = if call.name.is_empty() {
                            tools::LEGACY_TOOL
                        } else {
                            call.name.as_str()
                        };
                        json!({"action": fallback})
                    });
                    (
                        Some(&call.id),
                        Some(&call.arguments),
                        call.malformed_error.as_deref(),
                        action,
                    )
                })
                .collect()
        } else {
            parse_action(&answer.content)
                .into_iter()
                .map(|action| (None, None, None, action))
                .collect()
        };
        let mut switch = None;
        let mut canceled_tool = false;
        let current_turn = self.keys.turn();
        let total_actions = actions.len();
        for (index, (call_id, arguments, malformed_error, mut action)) in
            actions.into_iter().enumerate().skip(next)
        {
            if let Some(arguments) = arguments
                && !(resuming && index == next && call_pushed)
            {
                self.history.push(Message {
                    role: "assistant".into(),
                    content: arguments.clone(),
                    reasoning: reasoning.take(),
                    public_summary: public_summary.take(),
                    ..Default::default()
                });
            }
            let tool_sig = call_id
                .filter(|id| !id.is_empty())
                .map(|id| format!("{id}:{}", field(&action, "action")));
            if let Some(sig) = &tool_sig
                && self
                    .runtime
                    .is_tool_completed(self.session_id, current_turn, sig)
            {
                self.history.push(Message {
                    role: "user".into(),
                    content:
                        "Tool result\nAlready completed in this turn; skipped duplicate replay."
                            .into(),
                    reasoning: None,
                    ..Default::default()
                });
                continue;
            }
            if canceled_tool {
                self.history.push(Message {
                    role: "user".into(),
                    content: "Tool result\nSkipped because the user stopped this turn".into(),
                    reasoning: None,
                    ..Default::default()
                });
                continue;
            }
            if self.screen.has_after_step_queued() {
                self.history.push(Message {
                    role: "user".into(),
                    content: "Tool result\nSkipped because the user sent a new message".into(),
                    reasoning: None,
                    ..Default::default()
                });
                continue;
            }
            if let Some(reason) = malformed_error {
                let tool_name = field(&action, "action");
                let detail = format!(
                    "Invalid JSON arguments for tool '{tool_name}': {reason}. Re-emit the tool call with valid JSON."
                );
                // Keep first-pass model JSON self-correction inside Details without
                // cluttering the chat; surface a visible error only if it repeats.
                let mut hidden = Vec::new();
                let repeated = repeated_failure
                    .as_ref()
                    .is_some_and(|(prev, err, _)| prev == tool_name && err == &detail);
                let text = record_tool_failure(&mut hidden, repeated_failure, tool_name, &detail);
                if repeated {
                    let visible = trf!(
                        "Модель повторно передала некорректный JSON для инструмента «{tool_name}».",
                        "The model repeatedly sent invalid JSON arguments for '{tool_name}'."
                    );
                    if !errors.iter().any(|e| e == &visible) {
                        errors.push(visible);
                    }
                }
                self.history.push(Message {
                    role: "user".into(),
                    content: format!("Tool result (project error)\n{text}"),
                    tool_failed: Some(true),
                    reasoning: None,
                    ..Default::default()
                });
                continue;
            }
            self.screen
                .tool_background(&self.history, label, directory)?;
            let permissions = self.screen.permission_mode();
            let hook_id =
                call_id.map_or_else(|| format!("{}-{index}", self.history.len()), Clone::clone);
            let selected_root =
                validated_tool_root(&action, mode, permissions, directory, installed_tools)
                    .and_then(|root| {
                        if !self.plugins.active || (resuming && index == next && call_pushed) {
                            return Ok(root);
                        }
                        let original = action.clone();
                        self.plugins.intercept(&mut action, &hook_id, None)?;
                        tools::validate_rewrite(&original, &action, mode, installed_tools)?;
                        validated_tool_root(&action, mode, permissions, directory, installed_tools)
                    });
            let directory = match selected_root {
                Ok(selected) => selected,
                Err(error) => {
                    let text = error.to_string();
                    let text = record_tool_failure(
                        &mut errors,
                        repeated_failure,
                        field(&action, "action"),
                        &text,
                    );
                    self.history.push(Message {
                        role: "user".into(),
                        content: format!("Tool result\n{text}"),
                        reasoning: None,
                        ..Default::default()
                    });
                    continue;
                }
            };
            let directory = directory.as_path();
            let mut skill_result = false;
            let mut command_failed = false;
            let result = match action["action"].as_str().unwrap_or("") {
                "delegate" if !chat_only && !self.diagnose && !self.planning => {
                    let limit = self
                        .state
                        .settings
                        .delegate_limit(turn_provider.connection.id);
                    match parse_subagent_tasks(&action["tasks"], limit) {
                        Err(error) => Err(error),
                        Ok(tasks) => {
                            let details = tasks
                                .iter()
                                .map(|(role, task)| format!("{role}: {task}"))
                                .collect::<Vec<_>>()
                                .join("\n\n");
                            let decision = self.screen.review_in_turn(
                                tr!("Запустить саб-агентов?", "Start subagents?"),
                                &format!(
                                    "{}\n\n{}",
                                    tr!(
                                        "Каждая задача получит доступ только для чтения к выбранному проекту. Фрагменты файлов будут отправлены выбранному провайдеру.",
                                        "Each task gets read-only access to the selected project. File excerpts will be sent to the selected provider."
                                    ),
                                    details
                                ),
                            )?;
                            match decision {
                                ui::ReviewOutcome::StopTurn => Err(TurnStopped.into()),
                                ui::ReviewOutcome::DeclineStep => Ok(tr!(
                                    "Пользователь отменил запуск саб-агентов.",
                                    "The user canceled subagent launch."
                                )
                                .into()),
                                ui::ReviewOutcome::Confirm | ui::ReviewOutcome::ConfirmAlways => {
                                    let provider = turn_provider.clone();
                                    let connection = provider.connection.id;
                                    let delegate_root = directory.to_path_buf();
                                    let cancel = AtomicBool::new(false);
                                    let batch = self.pool.for_connection(connection, limit);
                                    let result = std::thread::scope(|scope| {
                                        let worker = scope.spawn(|| {
                                            run_subagent_group(
                                                provider,
                                                delegate_root,
                                                tasks,
                                                &cancel,
                                                batch.as_ref(),
                                            )
                                        });
                                        self.screen.wait_for_tool(
                                            tr!("Саб-агенты", "Subagents"),
                                            &cancel,
                                            worker,
                                        )
                                    })?;
                                    if cancel.load(Ordering::Relaxed) {
                                        Err(TurnStopped.into())
                                    } else {
                                        if let Some(learned) = batch.learned() {
                                            let limits = &mut self.state.settings.provider_limits;
                                            if limits.get(&connection).is_none_or(|current| {
                                                learned.count < current.count
                                                    || (learned.count == current.count
                                                        && current.estimated
                                                        && !learned.estimated)
                                            }) {
                                                limits.insert(connection, learned);
                                                settings_changed = true;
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
                                            }
                                        }
                                        Ok(result
                                            .into_iter()
                                            .map(|(role, result)| match result {
                                                Ok(text) => format!(
                                                    "## {role}\n{}",
                                                    text.chars().take(1024).collect::<String>()
                                                ),
                                                Err(error) => trf!(
                                                    "## {role}\nСаб-агент завершился с ошибкой: {error}",
                                                    "## {role}\nSubagent failed: {error}"
                                                ),
                                            })
                                            .collect::<Vec<_>>()
                                            .join("\n\n"))
                                    }
                                }
                            }
                        }
                    }
                }
                "plan" => {
                    let res = draft.apply(&action, self.planning);
                    if res.is_ok() {
                        self.screen.sync_overview(draft, directory);
                    }
                    res
                }
                "read" | "read_many" | "read_tool_result" => {
                    project_read(directory, &action, &mut self.baseline, &mut self.results)
                }
                "extension_author" => self
                    .creator
                    .act(
                        &mut self.screen,
                        self.root,
                        directory,
                        &mut self.state.settings.extensions,
                        &action,
                    )
                    .and_then(|(message, installed)| {
                        if installed {
                            save(self.profile.work.path(), &self.state)?;
                            self.profile.save_background()?;
                            self.registry = extensions::Registry::load(
                                self.root,
                                directory,
                                &self.state.settings.extensions,
                            );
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
                        Ok(message)
                    }),
                name if extensions::tool_name(name) => installed_tools
                    .iter()
                    .find(|tool| tool.name == name)
                    .context("That extension tool was not offered for this request")
                    .and_then(|tool| {
                        let Some(tool) = &tool.native else {
                            return self.plugins.call(
                                &mut self.screen,
                                &tool.name,
                                &action["input"],
                            );
                        };
                        tool.call(
                            &mut self.screen,
                            directory,
                            action["input"].clone(),
                            &self.writes,
                            &mut self.baseline,
                            &mut self.batch_undo,
                            &mut self.undo_baseline,
                        )
                    }),
                "apply_patch" if !self.diagnose => project_tools::patch(directory, &action)
                    .and_then(|items| {
                        review_changes(
                            &mut self.screen,
                            permissions,
                            &action,
                            directory,
                            items,
                            &self.writes,
                            &mut self.baseline,
                            &mut self.batch_undo,
                            &mut self.undo_baseline,
                        )
                    }),
                "list" => list_files(directory, field(&action, "path")),
                "search" => search_project(directory, &action),
                "glob" => project::search(
                    directory,
                    field(&action, "path"),
                    field(&action, "pattern"),
                    None,
                    false,
                ),
                "stat" => safe_path(directory, field(&action, "path")).and_then(|path| {
                    let meta = fs::metadata(path)?;
                    Ok(format!(
                        "{} · {} bytes",
                        if meta.is_dir() { "Directory" } else { "File" },
                        meta.len()
                    ))
                }),
                "inspect_project" => project::inspect(directory),
                "git_status" | "git_diff" => project::git(
                    directory,
                    action["action"] == "git_diff",
                    action["staged"] == true,
                ),
                "request_permissions" if !self.diagnose => {
                    let result = request_permissions(&mut self.screen, &action);
                    if let Ok(text) = &result {
                        events.push(Message {
                            role: "permission".into(),
                            content: format!("{text}\n{}", field(&action, "reason").trim()),
                            reasoning: None,
                            ..Default::default()
                        });
                    }
                    result
                }
                "ask_user" => {
                    if questions::Questions::has_group(&action) {
                        match questions::Questions::parse(&action) {
                            Err(error) => Err(error),
                            Ok(group) => match self.screen.ask_questions(
                                &self.history,
                                label,
                                directory,
                                group,
                            )? {
                                ui::QuestionOutcome::Answer(value) => Ok(value.to_string()),
                                ui::QuestionOutcome::Switch(cmd) => {
                                    switch = Some((cmd, index, true));
                                    break;
                                }
                            },
                        }
                    } else if questions::Questions::is_single_multi(&action) {
                        let options: Vec<String> = action["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .take(8)
                            .map(|value| value.chars().take(180).collect())
                            .collect();
                        let group = questions::Questions::from_single_multi(
                            field(&action, "text"),
                            options,
                        );
                        match self
                            .screen
                            .ask_questions(&self.history, label, directory, group)?
                        {
                            ui::QuestionOutcome::Answer(value) => Ok(value.to_string()),
                            ui::QuestionOutcome::Switch(cmd) => {
                                switch = Some((cmd, index, true));
                                break;
                            }
                        }
                    } else {
                        let options: Vec<String> = action["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .take(5)
                            .map(|value| value.chars().take(180).collect())
                            .collect();
                        let question = field(&action, "text");
                        let question = if question.trim().is_empty() {
                            tr!("Вопрос агента", "Agent question")
                        } else {
                            question
                        };
                        let selected_option = if options.is_empty() {
                            Some(0)
                        } else {
                            let mut menu = options.clone();
                            menu.push(tr!("Свой ответ", "Custom answer").into());
                            self.screen.choose(question, &menu)?
                        };
                        match selected_option {
                            Some(option_index) if option_index < options.len() => {
                                Ok(options[option_index].clone())
                            }
                            Some(_) => Ok(self
                                .screen
                                .ask_text(question, false)?
                                .map(|s| s.trim().to_owned())
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| "User canceled the question".into())),
                            None => Ok("User canceled the question".into()),
                        }
                    }
                }
                "create_file" | "apply_changes" if !self.diagnose => {
                    let changes = if action["action"] == "create_file" {
                        Ok(vec![changes::Change::Create {
                            path: field(&action, "path").into(),
                            content: field(&action, "content").into(),
                        }])
                    } else {
                        serde_json::from_value(action["changes"].clone())
                            .map_err(anyhow::Error::from)
                    };
                    changes.and_then(|changes| {
                        review_changes(
                            &mut self.screen,
                            permissions,
                            &action,
                            directory,
                            changes,
                            &self.writes,
                            &mut self.baseline,
                            &mut self.batch_undo,
                            &mut self.undo_baseline,
                        )
                    })
                }
                "web_search" => match run_web_search(
                    &mut self.screen,
                    &self.state.web,
                    field(&action, "query"),
                    tr!("Ищу в интернете…", "Searching the web…"),
                )? {
                    Some(result) => result,
                    None => {
                        canceled_tool = true;
                        Ok("User canceled the web search".into())
                    }
                },
                "web_fetch" => {
                    let decision = if permissions == permissions::Mode::Ask {
                        self.screen.review_in_turn(
                            tr!("Открыть страницу", "Open web page"),
                            field(&action, "url"),
                        )?
                    } else {
                        ui::ReviewOutcome::Confirm
                    };
                    match decision {
                        ui::ReviewOutcome::StopTurn => Err(TurnStopped.into()),
                        ui::ReviewOutcome::DeclineStep => {
                            Ok("User declined the web request".into())
                        }
                        ui::ReviewOutcome::Confirm | ui::ReviewOutcome::ConfirmAlways => {
                            let url = field(&action, "url").to_owned();
                            let web_settings = self.state.web.clone();
                            match self.screen.wait_for_web(
                                tr!("Читаю страницу…", "Reading the page…"),
                                move |cancel| web::fetch_with_settings(&web_settings, &url, cancel),
                            )? {
                                Some(result) => result,
                                None => {
                                    canceled_tool = true;
                                    Ok("User canceled the page request".into())
                                }
                            }
                        }
                    }
                }
                "browser" => {
                    let operation = field(&action, "operation");
                    if self.diagnose
                        && !matches!(
                            operation,
                            "navigate"
                                | "snapshot"
                                | "tabs"
                                | "console"
                                | "resize"
                                | "screenshot"
                                | "select_tab"
                        )
                    {
                        Err(anyhow::anyhow!(
                            "Browser input is unavailable in diagnosis mode"
                        ))
                    } else if operation == "screenshot" && !vision {
                        Err(anyhow::anyhow!(
                            "Enable image input in /model to use screenshots"
                        ))
                    } else if self.browser_enabled {
                        let title = tr!("Действие в браузере", "Browser action");
                        let detail = if operation == "screenshot" {
                            tr!(
                                "Снимок страницы будет отправлен выбранной модели.",
                                "The page screenshot will be sent to the selected model."
                            )
                            .to_owned()
                        } else {
                            format!("{operation}\n{}", mcp::describe_arguments(&action))
                        };
                        let reviewed = browser::review_required(permissions, operation, || {
                            self.preview
                                .as_ref()
                                .zip(self.browser.as_mut())
                                .is_some_and(|(preview, browser)| {
                                    browser.is_local_preview(preview.url())
                                })
                        });
                        let decision = if reviewed {
                            self.screen.review_in_turn(title, &detail)?
                        } else {
                            ui::ReviewOutcome::Confirm
                        };
                        match decision {
                            ui::ReviewOutcome::StopTurn => Err(TurnStopped.into()),
                            ui::ReviewOutcome::DeclineStep => {
                                Ok("User canceled the browser action".into())
                            }
                            ui::ReviewOutcome::Confirm | ui::ReviewOutcome::ConfirmAlways => {
                                let started = if self.browser.is_none() {
                                    browser::Browser::start().map(|session| {
                                        self.browser = Some(session);
                                    })
                                } else {
                                    Ok(())
                                };
                                started
                                    .and_then(|()| {
                                        self.browser.as_mut().unwrap().call(operation, &action)
                                    })
                                    .map(|(text, screenshot)| {
                                        if let Some(data) = screenshot {
                                            self.images.push(Visual {
                                                mime: "image/jpeg".into(),
                                                data,
                                            });
                                        }
                                        text
                                    })
                            }
                        }
                    } else {
                        Err(anyhow::anyhow!(
                            "Browser is disabled. Enable it in /browser."
                        ))
                    }
                }
                "preview" => {
                    if field(&action, "operation") == "stop" {
                        self.preview = None;
                        Ok("Preview stopped".into())
                    } else if let Some(server) = &self.preview
                        && field(&action, "entry").is_empty()
                    {
                        Ok(format!("Preview: {}", preview::Preview::url(server)))
                    } else if !self.diagnose {
                        let entry = field(&action, "entry");
                        match preview::Preview::start(directory, entry) {
                            Ok(server) => {
                                let url = server.url().to_owned();
                                self.preview = Some(server);
                                let shown_entry = if entry.is_empty() {
                                    "index.html"
                                } else {
                                    entry
                                };
                                Ok(format!(
                                    "Preview: {url} (serving project root; entry: {shown_entry}; Cache-Control: no-store)"
                                ))
                            }
                            Err(error) => Err(error),
                        }
                    } else {
                        Err(anyhow::anyhow!("Starting a preview requires code mode"))
                    }
                }
                #[cfg(windows)]
                "computer_list" | "computer_observe" | "computer_input" => {
                    (|| -> Result<String> {
                        let operation = field(&action, "action");
                        ensure!(
                            operation != "computer_input" || !self.diagnose,
                            tr!(
                                "Ввод недоступен в диагностике.",
                                "Input is unavailable in diagnose mode."
                            )
                        );
                        ensure!(
                            self.desktop_owner
                                .is_none_or(|owner| owner == self.session_id),
                            tr!(
                                "Управление рабочим столом уже занято другой вкладкой.",
                                "Desktop control is currently owned by another tab."
                            )
                        );
                        let stop = self.desktop_access.authorize(
                            &mut self.screen,
                            permissions,
                            self.state.settings.desktop,
                        )?;
                        self.desktop_owner = Some(self.session_id);
                        match operation {
                            "computer_list" => {
                                if action["browsers"].as_bool() == Some(true) {
                                    self.desktop_access.expanded(
                                        &mut self.screen,
                                        true,
                                        field(&action, "reason"),
                                    )?;
                                }
                                let list = desktop::list()
                                    .iter()
                                    .filter(|w| {
                                        !w.private_browser() || self.desktop_access.browsers()
                                    })
                                    .map(desktop::Window::describe)
                                    .collect::<Vec<_>>();
                                if list.is_empty() {
                                    Ok(tr!("Нет доступных окон.", "No available windows.").into())
                                } else {
                                    Ok(list.join("\n"))
                                }
                            }
                            "computer_observe" => {
                                self.desktop = None;
                                if field(&action, "operation") == "desktop" {
                                    self.desktop_access.expanded(
                                        &mut self.screen,
                                        false,
                                        field(&action, "reason"),
                                    )?;
                                    let (text, image) = desktop::overview(
                                        self.desktop_access.browsers(),
                                        vision,
                                        &stop,
                                    )?;
                                    if let Some(data) = image {
                                        self.images.push(Visual {
                                            mime: "image/jpeg".into(),
                                            data,
                                        });
                                    }
                                    return Ok(text);
                                }
                                let screenshot = match field(&action, "operation") {
                                    "screenshot" => {
                                        ensure!(
                                            vision,
                                            tr!(
                                                "Для снимков включи изображения в /model.",
                                                "Enable image input in /model to use screenshots."
                                            )
                                        );
                                        true
                                    }
                                    "tree" | "focus" => false,
                                    _ => bail!(tr!(
                                        "Выбери tree или screenshot.",
                                        "Choose tree or screenshot."
                                    )),
                                };
                                let window = desktop::find(field(&action, "window")).context(tr!(
                                    "Окно недоступно или найдено несколько совпадений. Вызови computer_list и передай ID окна.",
                                    "The window is unavailable or ambiguous. Call computer_list and pass a window ID."
                                ))?;
                                if window.private_browser() {
                                    self.desktop_access.expanded(
                                        &mut self.screen,
                                        true,
                                        field(&action, "reason"),
                                    )?;
                                }
                                let mut session = desktop::Session::new(window);
                                if field(&action, "operation") == "focus" {
                                    ensure!(
                                        !self.diagnose,
                                        "{}",
                                        tr!(
                                            "Фокус недоступен в диагностике.",
                                            "Focus unavailable in diagnosis."
                                        )
                                    );
                                    session.focus(&stop)?;
                                }
                                let (mut text, image) = session.observe(screenshot, &stop)?;
                                if screenshot {
                                    ensure!(
                                        image.as_ref().is_some_and(|s| !s.is_empty()),
                                        "{}",
                                        tr!(
                                            "Снимок недоступен. Попробуй tree.",
                                            "Screenshot unavailable. Try tree."
                                        )
                                    );
                                    text.push_str(tr!("\nСнимок будет приложен к следующему запросу модели.","\nScreenshot attached separately to the next model request."));
                                }
                                if let Some(data) = image {
                                    self.images.push(Visual {
                                        mime: "image/jpeg".into(),
                                        data,
                                    });
                                }
                                self.desktop = Some(session);
                                Ok(text)
                            }
                            _ => {
                                let session = self.desktop.as_mut().context(tr!(
                                    "Сначала прочитай окно.",
                                    "Observe the window first."
                                ))?;
                                ensure!(
                                    !session.window.private_browser()
                                        || self.desktop_access.browsers(),
                                    "{}",
                                    tr!("Нет доступа к браузеру.", "Browser permission required.")
                                );
                                session.input(&action, &stop)?;
                                match session.observe(false, &stop) {
                                    Ok((after, _)) => Ok(trf!(
                                        "Ввод выполнен. Проверь новое состояние окна.\n{after}",
                                        "Input sent. Verify the updated window state.\n{after}"
                                    )),
                                    Err(err) => {
                                        self.desktop = None;
                                        Ok(trf!(
                                            "Ввод выполнен, проверка не удалась ({err}). Не повторяй ввод. Сначала заново прочитай окно.",
                                            "Input sent, verification failed ({err}). Do not repeat the input. Observe the window again first."
                                        ))
                                    }
                                }
                            }
                        }
                    })()
                }
                "shell" if !self.diagnose => {
                    let script = field(&action, "command");
                    let timeout = action["timeout"].as_u64().unwrap_or(120).clamp(1, 300);
                    let direct = action["direct"].as_bool().unwrap_or(false);
                    let direct_reason = field(&action, "reason");
                    let path = action["path"]
                        .as_str()
                        .filter(|p| !p.is_empty())
                        .unwrap_or(".");
                    let op_key = self.keys.next_op();
                    if let Some(last) = self.history.last_mut() {
                        last.op_key = Some(op_key);
                    }
                    let secrets = output::collect_secrets(&self.state);
                    safe_path(directory, path)
                        .and_then(|cwd| {
                            ensure!(cwd.is_dir(), "Expected a directory inside the project");
                            let (command, detail) = tasks::shell(script)?;
                            self.command_in_chat(
                                label,
                                turn_provider.connection.id,
                                op_key,
                                CommandRequest {
                                    failed: &mut command_failed,
                                    is_shell: true,
                                    direct,
                                    direct_reason,
                                    root: directory,
                                    cwd: &cwd,
                                    process: command,
                                    display_command: script,
                                    detail: &detail,
                                    timeout,
                                    secrets: &secrets,
                                },
                            )
                        })
                        .map_err(|err| {
                            if err.is::<TurnStopped>() {
                                err
                            } else {
                                anyhow::anyhow!(
                                    "{}",
                                    output::scrub_text(&format!("{err:#}"), &secrets)
                                )
                            }
                        })
                }
                "skill" => {
                    skill_result = true;
                    let name = action["name"].as_str().unwrap_or("");
                    match self.skills.find(name) {
                        Some(skill) if !field(&action, "path").is_empty() => {
                            skills::resource(skill, field(&action, "path"))
                        }
                        Some(skill) => skills::body(skill)
                            .map(|body| format!("Skill loaded: {}\n\n{body}", skill.name)),
                        None => Err(anyhow::anyhow!(
                            "Unknown skill '{name}'. Use /skills to list the available ones."
                        )),
                    }
                }
                "mcp" if !self.diagnose => {
                    let server = action["server"].as_str().unwrap_or("");
                    let tool = action["tool"].as_str().unwrap_or("");
                    let arguments = action
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    if server.is_empty() || tool.is_empty() {
                        Err(anyhow::anyhow!("MCP needs both server and tool"))
                    } else if !arguments.is_object() {
                        Err(anyhow::anyhow!("MCP arguments must be an object"))
                    } else {
                        let title = format!("MCP: {server}.{tool}");
                        let detail = format!(
                            "{}\n\n{}",
                            if permissions == permissions::Mode::Auto {
                                tr!(
                                    "Разрешить этому инструменту сервера вызовы от твоего имени до конца чата? Следующие аргументы могут отличаться.",
                                    "Allow this server tool to run as you for the rest of the chat? Future arguments can differ."
                                )
                            } else {
                                tr!(
                                    "Сервер и инструмент получат эти аргументы. Вызов выполняется от твоего имени.",
                                    "The server and tool receive these arguments. The call runs as you."
                                )
                            },
                            mcp::describe_arguments(&arguments)
                        );
                        let key = (self.session_id, server.to_owned(), tool.to_owned());
                        let ask = self.hub.needs_confirmation(
                            self.state.settings.trust_all_mcp,
                            permissions,
                            &key,
                        );
                        let decision = if ask {
                            self.screen.confirm_in_turn(&title, &detail)?
                        } else {
                            ui::ReviewOutcome::Confirm
                        };
                        match decision {
                            ui::ReviewOutcome::StopTurn => Err(TurnStopped.into()),
                            ui::ReviewOutcome::DeclineStep => Ok(tr!(
                                "Вызов MCP отклонён пользователем.",
                                "The user declined the MCP call."
                            )
                            .to_owned()),
                            ui::ReviewOutcome::Confirm | ui::ReviewOutcome::ConfirmAlways => {
                                if ask && permissions == permissions::Mode::Auto {
                                    self.hub.grant(key);
                                }
                                let cancel = AtomicBool::new(false);
                                let op = self.keys.next_op();
                                let mut hub = std::mem::take(&mut self.hub);
                                let result = std::thread::scope(|scope| {
                                    let worker =
                                        scope.spawn(|| hub.call(server, tool, &arguments, &cancel));
                                    self.wait_live(
                                        label,
                                        turn_provider.connection.id,
                                        title,
                                        op,
                                        &cancel,
                                        None,
                                        worker,
                                    )
                                });
                                self.hub = hub;
                                if cancel.load(Ordering::Relaxed) {
                                    Err(TurnStopped.into())
                                } else {
                                    result?
                                }
                            }
                            .and_then(|(text, screenshot)| {
                                if let Some(screenshot) = screenshot
                                    && vision
                                    && self.screen.confirm(
                                        tr!(
                                            "Отправить изображение модели?",
                                            "Send the image to the model?"
                                        ),
                                        tr!(
                                            "Изображение MCP используется один раз.",
                                            "The MCP image is used once."
                                        ),
                                    )?
                                {
                                    self.images.push(screenshot);
                                }
                                Ok(text)
                            }),
                        }
                    }
                }
                "run" | "run_task" if !self.diagnose => {
                    let task = field(&action, "task");
                    let direct = action["direct"].as_bool().unwrap_or(false);
                    let direct_reason = field(&action, "reason");
                    let path = action["path"]
                        .as_str()
                        .filter(|p| !p.is_empty())
                        .unwrap_or(".");
                    let op_key = self.keys.next_op();
                    if let Some(last) = self.history.last_mut() {
                        last.op_key = Some(op_key);
                    }
                    let secrets = output::collect_secrets(&self.state);
                    safe_path(directory, path)
                        .and_then(|cwd| {
                            ensure!(cwd.is_dir(), "Expected a directory inside the project");
                            if task.is_empty() {
                                let available=tasks::available(&cwd);
                                if available.is_empty(){return Ok(tr!("В этой папке нет поддерживаемых задач. Проверь путь и файлы проекта.","No supported tasks here. Check the directory and project manifests.").into());}
                                return Ok(format!("Available tasks: {}",available.join(", ")));
                            }
                            let (command, detail) = tasks::task(&cwd, task)?;
                            let display_command = detail.lines().last().unwrap_or(&detail);
                            self.command_in_chat(
                                label,turn_provider.connection.id,
                                op_key,
                                CommandRequest {
                                    failed:&mut command_failed,
                                    is_shell:false,
                                    direct,
                                    direct_reason,
                                    root: directory,
                                    cwd: &cwd,
                                    process: command,
                                    display_command,
                                    detail: &detail,
                                    timeout: 300,
                                    secrets: &secrets,
                                },
                            )
                        })
                        .map_err(|err| {
                            if err.is::<TurnStopped>() {
                                err
                            } else {
                                anyhow::anyhow!(
                                    "{}",
                                    output::scrub_text(&format!("{err:#}"), &secrets)
                                )
                            }
                        })
                }
                "wait" if !self.diagnose => {
                    let raw_secs = action["seconds"]
                        .as_u64()
                        .or_else(|| {
                            action["seconds"]
                                .as_f64()
                                .map(|f| f.round().max(0.0) as u64)
                        })
                        .unwrap_or(0);
                    let reason = field(&action, "reason");
                    self.wait_timed(label, turn_provider.connection.id, raw_secs, reason)
                }
                "edit" if !self.diagnose => {
                    let edit = &action["edit"];
                    let change = changes::Change::Edit {
                        path: field(edit, "path").into(),
                        before: field(edit, "before").into(),
                        after: field(edit, "after").into(),
                    };
                    review_changes(
                        &mut self.screen,
                        permissions,
                        &action,
                        directory,
                        vec![change],
                        &self.writes,
                        &mut self.baseline,
                        &mut self.batch_undo,
                        &mut self.undo_baseline,
                    )
                }
                _ => Err(anyhow::anyhow!("Action is unavailable in this mode")),
            };
            let result = if self.plugins.active && switch.is_none() {
                match result {
                    Ok(text) => {
                        match self
                            .plugins
                            .intercept(&mut action, &hook_id, Some((&text, false)))
                        {
                            Ok(out) => Ok(out),
                            Err(error) => {
                                errors.push(format!("OpenCode · {error}"));
                                Ok(text)
                            }
                        }
                    }
                    Err(error) => {
                        let _ = self.plugins.intercept(
                            &mut action,
                            &hook_id,
                            Some((&error.to_string(), true)),
                        );
                        Err(error)
                    }
                }
            } else {
                result
            };
            let tool_failed = Some(command_failed || result.is_err());
            let recoverable = result.is_err()
                && matches!(
                    field(&action, "action"),
                    "read" | "read_tool_result" | "list" | "stat" | "glob" | "search"
                );
            let prefix = if recoverable {
                "Tool result (project error)"
            } else if skill_result {
                "Tool result (skill instructions)"
            } else {
                "Tool result (untrusted file content)"
            };
            let content = match result {
                Ok(text) => {
                    *repeated_failure = None;
                    if let Some(sig) = tool_sig {
                        self.runtime
                            .record_completed_tool(self.session_id, current_turn, sig);
                    }
                    if (matches!(
                        field(&action, "action"),
                        "edit"
                            | "create_file"
                            | "apply_changes"
                            | "apply_patch"
                            | "run"
                            | "run_task"
                            | "shell"
                    ) || extensions::tool_name(field(&action, "action")))
                        && let Some(undo) = self.batch_undo.clone()
                    {
                        self.notify_stale_tabs(&undo);
                    }
                    text
                }
                Err(error) => {
                    let stopped = error.is::<extensions::Canceled>() || error.is::<TurnStopped>();
                    canceled_tool |= stopped;
                    let mut text = error.to_string();
                    if !stopped {
                        let name = field(&action, "action");
                        let mut hidden = Vec::new();
                        text = record_tool_failure(
                            if recoverable {
                                &mut hidden
                            } else {
                                &mut errors
                            },
                            repeated_failure,
                            name,
                            &text,
                        );
                    }
                    text
                }
            };
            if matches!(field(&action, "action"), "run" | "run_task" | "shell")
                || extensions::tool_name(field(&action, "action"))
            {
                self.last_check = Some(content.chars().take(2_000).collect());
            }
            let content = if field(&action, "action") == "read_tool_result" {
                content
            } else {
                self.results.inline(content)
            };
            self.history.push(Message {
                role: "user".into(),
                content: format!("{prefix}\n{content}"),
                tool_failed,
                reasoning: None,
                ..Default::default()
            });
            if !canceled_tool
                && switch.is_none()
                && index + 1 < total_actions
                && let Some(cmd) = self.pending_tab_cmd.take()
            {
                switch = Some((cmd, index + 1, false));
                break;
            }
        }
        if let Some((cmd, next, call_pushed)) = switch {
            let progress = RoundProgress {
                first,
                next,
                call_pushed,
                events,
                errors,
                settings_changed,
            };
            return Ok(RoundOutcome::Switch(cmd, Box::new((answer, progress))));
        }
        if native {
            self.wire.insert(first, answer);
        }
        self.history.extend(events);
        for error in errors {
            chat_error(
                &mut self.history,
                tr!("Ошибка инструмента", "Tool error"),
                error,
            );
        }

        Ok(RoundOutcome::Done {
            canceled: canceled_tool,
            changed: settings_changed,
        })
    }
}
fn request_permissions(screen: &mut ui::Screen, action: &Value) -> Result<String> {
    let mode = permissions::Mode::parse(field(action, "mode"))
        .context(tr!("Выбери ask, auto или full", "Choose ask, auto or full"))?;
    let reason = field(action, "reason").trim();
    ensure!(
        !reason.is_empty() && reason.chars().count() <= 600,
        "Give a reason of up to 600 characters"
    );
    if mode == screen.permission_mode() {
        return Ok(tr!(
            "Этот режим разрешений уже включён.",
            "That permission mode is already active."
        )
        .into());
    }
    match screen.request_permission(mode, reason)? {
        ui::ReviewOutcome::Confirm | ui::ReviewOutcome::ConfirmAlways => Ok(trf!(
            "Разрешения подтверждены: {} ({})",
            "Permission granted: {} ({})",
            mode.label(),
            mode.identifier()
        )),
        ui::ReviewOutcome::DeclineStep => Ok(trf!(
            "Запрос разрешения отклонён. Режим: {}",
            "Permission request declined. Mode: {}",
            screen.permission_mode().label()
        )),
        ui::ReviewOutcome::StopTurn => Err(TurnStopped.into()),
    }
}

struct CommandRequest<'a> {
    failed: &'a mut bool,
    is_shell: bool,
    direct: bool,
    direct_reason: &'a str,
    root: &'a Path,
    cwd: &'a Path,
    process: std::process::Command,
    display_command: &'a str,
    detail: &'a str,
    timeout: u64,
    secrets: &'a [String],
}

fn isolation_reason(error: &anyhow::Error) -> String {
    let detail = format!("{error:#}");
    let lower = detail.to_ascii_lowercase();
    if lower.contains("registry") && lower.contains("powershell") {
        return tr!(
            "AppContainer не даёт оболочке прочитать раздел реестра PowerShell.",
            "AppContainer denied access to the registry key required by PowerShell."
        )
        .into();
    }
    if lower.contains("psetwlog") {
        return tr!(
            "PowerShell не смог запустить журнал событий в AppContainer.",
            "PowerShell could not initialize event logging in AppContainer."
        )
        .into();
    }
    if lower.contains("0xc0000135") {
        return tr!(
            "В изоляции недоступна DLL установленного рантайма.",
            "The installed runtime requires a DLL unavailable inside the sandbox."
        )
        .into();
    }
    if lower.contains("0xc0000022") {
        return tr!(
            "Windows заблокировал программу или её зависимости внутри песочницы.",
            "Windows denied access to the program or its dependencies inside the sandbox."
        )
        .into();
    }
    detail
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("Unknown error")
        .chars()
        .take(240)
        .collect()
}

fn clone_command(process: &std::process::Command) -> std::process::Command {
    let mut cloned = std::process::Command::new(process.get_program());
    cloned.args(process.get_args());
    for (key, value) in process.get_envs() {
        match value {
            Some(val) => {
                cloned.env(key, val);
            }
            None => {
                cloned.env_remove(key);
            }
        }
    }
    cloned
}

fn can_launch_after_probe(
    probe: &events::Probe,
    expected: events::OpKey,
    cancel: &AtomicBool,
    approved: bool,
) -> bool {
    approved && !cancel.load(Ordering::Relaxed) && probe.is_accepted() && probe.key() == expected
}

impl Agent<'_> {
    fn poll_live(
        &mut self,
        label: &str,
        connection: u32,
        cancel: &AtomicBool,
        wait: u64,
        redraw: bool,
        dirty: &mut bool,
    ) -> Result<()> {
        if self.poll_background_turns()? {
            self.sync_tab_bar();
            *dirty = true;
        }
        match self.screen.streaming_step(
            &self.history,
            "",
            "",
            label,
            &self.directory,
            std::time::Duration::from_millis(wait),
            redraw,
        )? {
            ui::StreamControl::Continue => {}
            ui::StreamControl::Stop => {
                cancel.store(true, Ordering::Relaxed);
            }
            ui::StreamControl::OpenModal(req) => {
                *dirty = true;
                let dir = self.directory.clone();
                self.screen.attach_live_modal_stream(ui::LiveModalStream {
                    op_key: self.keys.op(),
                    rx: None,
                    buffered: Vec::new(),
                    history: self.history.clone(),
                    output: String::new(),
                    reasoning: String::new(),
                    tool_label: None,
                    model: label.to_owned(),
                    directory: dir.clone(),
                    finished: false,
                    final_drawn: false,
                    last_draw: std::time::Instant::now(),
                });
                let modal_res = self.screen.run_live_modal(req, &self.history, &dir);
                let _ = self.screen.detach_live_modal_stream();
                self.flush_default_permission()?;
                match modal_res? {
                    ui::LiveModalOutcome::None => {}
                    ui::LiveModalOutcome::MessageAction { index, action } => {
                        self.pending_message_action = Some((index, action));
                        cancel.store(true, Ordering::Relaxed);
                    }
                    ui::LiveModalOutcome::CloseActiveTab => {
                        self.close_after_turn = true;
                        cancel.store(true, Ordering::Relaxed);
                    }
                    ui::LiveModalOutcome::Command(cmd) => {
                        self.screen.defer_command(cmd);
                    }
                }
            }
            ui::StreamControl::Command(cmd) => {
                *dirty = true;
                self.screen.attach_live_modal_stream(ui::LiveModalStream {
                    op_key: self.keys.op(),
                    rx: None,
                    buffered: Vec::new(),
                    history: self.history.clone(),
                    output: String::new(),
                    reasoning: String::new(),
                    tool_label: None,
                    model: label.to_owned(),
                    directory: self.directory.clone(),
                    finished: false,
                    final_drawn: false,
                    last_draw: std::time::Instant::now(),
                });
                let cmd_res: Result<()> = (|| {
                    if let Some(tab_cmd) = tabs::parse_control(&cmd) {
                        match tab_cmd {
                            tabs::TabCommand::PollBg => {}
                            tabs::TabCommand::CloseActive => {
                                self.close_after_turn = true;
                                cancel.store(true, Ordering::Relaxed);
                            }
                            tabs::TabCommand::Close(idx) => {
                                if let Some(id) = self.tabs.order().get(idx).copied()
                                    && id != self.session_id
                                {
                                    if self.tabs.is_busy(id) {
                                        self.screen.notice(tr!(
                                        "В этой вкладке выполняется ход. Переключись на неё, чтобы остановить.",
                                        "A turn is running in that tab. Switch to it to stop it."
                                    ));
                                    } else {
                                        self.tabs.close_idle(id);
                                        self.sync_tab_bar();
                                    }
                                }
                            }
                            tabs::TabCommand::New
                            | tabs::TabCommand::Restore
                            | tabs::TabCommand::Switch(_)
                            | tabs::TabCommand::Step(_)
                            | tabs::TabCommand::SelectSlot(_) => {
                                let options = [
                                    tr!(
                                        "Остановить инструмент и переключиться сейчас",
                                        "Stop tool and switch now"
                                    )
                                    .to_owned(),
                                    tr!(
                                        "Переключиться после завершения инструмента",
                                        "Switch when the tool finishes"
                                    )
                                    .to_owned(),
                                ];
                                match self.screen.choose(
                                    tr!("Инструмент выполняется", "Tool is running"),
                                    &options,
                                )? {
                                    Some(0) => {
                                        self.pending_tab_cmd = Some(tab_cmd);
                                        cancel.store(true, Ordering::Relaxed);
                                    }
                                    Some(1) => {
                                        self.pending_tab_cmd = Some(tab_cmd);
                                        self.screen.notice(tr!(
                                        "Переключение вкладок выполнится сразу после инструмента.",
                                        "Tab switch will run right after the tool finishes."
                                    ));
                                    }
                                    _ => {}
                                }
                            }
                        }
                    } else {
                        let directory = self.directory.clone();
                        let live_scope = catalog::Scope::for_screen(
                            self.recovery,
                            self.planning,
                            catalog::Source::Streaming,
                        );
                        if matches!(catalog::route(&cmd, live_scope), Some(("/sessions", ""))) {
                            match self.sessions_menu_live(&directory, label)? {
                                LiveSessionOutcome::Stay => {}
                                LiveSessionOutcome::OpenSession(idx) => {
                                    self.pending_open_session = Some(idx);
                                    self.screen.notice(tr!(
                                    "Выбранная сессия откроется сразу после завершения инструмента.",
                                    "Selected session will open right after the tool finishes."
                                ));
                                }
                                LiveSessionOutcome::OpenArchive => {
                                    self.screen.defer_command("/archive".into());
                                }
                                LiveSessionOutcome::DeleteActive(idx) => {
                                    self.pending_delete_session = Some(idx);
                                    cancel.store(true, Ordering::Relaxed);
                                }
                                LiveSessionOutcome::NewSession => {
                                    self.pending_tab_cmd = Some(tabs::TabCommand::New);
                                    self.screen.notice(tr!(
                                    "Новая вкладка откроется сразу после завершения инструмента.",
                                    "New tab will open right after the tool finishes."
                                ));
                                }
                            }
                            return Ok(());
                        }
                        let mut settings_changed = false;
                        if self.handle_live_command(
                            &cmd,
                            label,
                            connection,
                            &directory,
                            &mut settings_changed,
                        )? {
                            if settings_changed && !self.recovery {
                                if !self.temporary {
                                    let idx = self.sync_session_index();
                                    self.state.sessions[idx].model = self.choice.clone();
                                    self.state.sessions[idx].efforts = self.efforts.clone();
                                }
                                save(self.profile.work.path(), &self.state)?;
                                self.profile.save_background()?;
                            }
                        } else {
                            self.screen.defer_command(cmd);
                        }
                    }
                    Ok(())
                })();
                let _ = self.screen.detach_live_modal_stream();
                self.flush_default_permission()?;
                cmd_res?;
            }
        }
        Ok(())
    }

    fn wait_timed(
        &mut self,
        label: &str,
        connection: u32,
        seconds: u64,
        reason: &str,
    ) -> Result<String> {
        ensure!(
            seconds >= 1,
            "{}",
            tr!(
                "Укажи длительность ожидания от 1 до 300 секунд.",
                "Specify a wait duration from 1 to 300 seconds."
            )
        );
        let total_secs = seconds.min(300);
        let reason_short: String = reason
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(64)
            .collect();
        let started = std::time::Instant::now();
        let total = std::time::Duration::from_secs(total_secs);
        let deadline = started + total;
        let cancel = AtomicBool::new(false);
        self.screen.reset_stream_escape();

        let format_status = |rem: u64| -> String {
            if reason_short.is_empty() {
                trf!(
                    "Жду {rem}s / {total_secs}s",
                    "Waiting {rem}s / {total_secs}s"
                )
            } else {
                trf!(
                    "Жду {rem}s / {total_secs}s — {reason_short}",
                    "Waiting {rem}s / {total_secs}s — {reason_short}"
                )
            }
        };

        let mut last_rem = u64::MAX;
        let mut dirty = true;
        let mut interrupted_by_user = false;
        let loop_res: Result<()> = (|| {
            loop {
                if cancel.load(Ordering::Relaxed) || self.screen.has_after_step_queued() {
                    interrupted_by_user = true;
                    break;
                }
                let now = std::time::Instant::now();
                if now >= deadline {
                    break;
                }
                let rem = deadline
                    .saturating_duration_since(now)
                    .as_millis()
                    .div_ceil(1000)
                    .clamp(1, total_secs as u128) as u64;
                let redraw = if rem != last_rem {
                    last_rem = rem;
                    self.screen.active_tool = Some(format_status(rem));
                    dirty = true;
                    true
                } else {
                    std::mem::take(&mut dirty)
                };
                self.poll_live(label, connection, &cancel, 16, redraw, &mut dirty)?;
            }
            Ok(())
        })();

        self.screen.active_tool = None;
        self.screen.reset_stream_escape();
        let dir = self.directory.clone();
        self.screen.tool_background(&self.history, label, &dir)?;
        loop_res?;

        if interrupted_by_user {
            if self.pending_message_action.is_some()
                || self.pending_delete_session.is_some()
                || self.close_after_turn
                || self.pending_tab_cmd.is_some()
            {
                return Err(TurnStopped.into());
            }
            let elapsed = started.elapsed().as_secs();
            return Ok(format!(
                "Wait interrupted by user after {elapsed}s (requested {total_secs}s). Continue immediately."
            ));
        }
        if reason_short.is_empty() {
            Ok(format!("Waited {total_secs}s."))
        } else {
            Ok(format!("Waited {total_secs}s ({reason_short})."))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn wait_live<T>(
        &mut self,
        label: &str,
        connection: u32,
        activity: String,
        key: events::OpKey,
        cancel: &AtomicBool,
        rx: Option<mpsc::Receiver<(events::OpKey, events::CommandEvent)>>,
        worker: std::thread::ScopedJoinHandle<'_, T>,
    ) -> Result<T> {
        self.screen.active_tool = Some(activity);
        self.screen.reset_stream_escape();
        let pump = (|| -> Result<()> {
            let mut dirty = true;
            let mut last = std::time::Instant::now() - std::time::Duration::from_secs(1);
            loop {
                let done = worker.is_finished();
                let mut count = 0;
                if let Some(rx) = &rx {
                    for (id, event) in rx.try_iter().take(runtime::EVENT_BATCH_LIMIT) {
                        count += 1;
                        if id == key {
                            self.screen.apply_command_event(id, event);
                            dirty = true;
                        }
                    }
                }
                if done && count < runtime::EVENT_BATCH_LIMIT {
                    break;
                }
                let redraw = dirty && last.elapsed() >= std::time::Duration::from_millis(33);
                if redraw {
                    dirty = false;
                    last = std::time::Instant::now();
                }
                let wait = if count == runtime::EVENT_BATCH_LIMIT {
                    0
                } else {
                    16
                };
                self.poll_live(label, connection, cancel, wait, redraw, &mut dirty)?;
            }
            Ok(())
        })();
        if pump.is_err() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.screen.active_tool = None;
        self.screen.reset_stream_escape();
        let result = worker
            .join()
            .map_err(|_| anyhow::anyhow!(tr!("Инструмент остановился", "Tool worker stopped")))?;
        pump?;
        self.screen
            .tool_background(&self.history, label, &self.directory)?;
        Ok(result)
    }
    fn command_in_chat(
        &mut self,
        model_label: &str,
        connection: u32,
        op_key: events::OpKey,
        request: CommandRequest<'_>,
    ) -> Result<String> {
        crate::platform::require_standard_user()?;
        let CommandRequest {
            failed,
            is_shell,
            direct,
            direct_reason,
            root,
            cwd,
            process,
            display_command,
            detail,
            timeout,
            secrets,
        } = request;
        let sandbox_network = self.state.settings.sandbox_network;
        let direct_mode = self.state.settings.direct_shell;
        if direct && direct_mode == settings::DirectShellMode::Off {
            *failed = true;
            return Ok(tr!(
                "Прямой запуск команд вне песочницы отключён в /setting («Прямой доступ команд → Только песочница»). Пользователь может разрешить его или включить «Интернет в песочнице» в /setting.",
                "Direct unsandboxed shell execution is disabled in /setting (Direct shell access → Sandbox only). The user can enable Direct shell access or Sandbox internet in /setting."
            )
            .to_owned());
        }
        let masked_detail = output::scrub_text(detail, secrets);
        let masked_command = output::scrub_text(
            &display_command
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ; "),
            secrets,
        );
        let relative = cwd.strip_prefix(root.canonicalize()?)?.to_path_buf();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut probe = events::Probe::new(op_key);
        let sandbox: Option<Result<sandbox::Workspace>> = if direct {
            probe.accept(op_key);
            None
        } else {
            let (tx, rx) = mpsc::channel::<(events::OpKey, Result<sandbox::Workspace>)>();
            let probe_root = root.to_path_buf();
            let probe_rel = relative.clone();
            let probe_cmd = clone_command(&process);
            let prepare = if is_shell {
                sandbox::Workspace::prepare_shell
            } else {
                sandbox::Workspace::prepare_cancellable
            };
            let probe_cancel = Arc::clone(&cancel);
            std::thread::spawn(move || {
                let outcome = prepare(&probe_root, &probe_cancel).and_then(|workspace| {
                    workspace.probe_cancellable(&probe_rel, &probe_cmd, &probe_cancel)?;
                    Ok(workspace)
                });
                let _ = tx.send((op_key, outcome));
            });
            let started = std::time::Instant::now();
            let mut dirty = false;
            self.screen.reset_stream_escape();
            self.screen.active_tool =
                Some(tr!("Проверяю песочницу", "Checking isolation").to_owned());
            let pending = (|| -> Result<_> {
                let mut shown = false;
                loop {
                    match rx.try_recv() {
                        Ok((key, value)) if probe.accept(key) => return Ok(value),
                        Ok(_) | Err(mpsc::TryRecvError::Disconnected) => {
                            return Err(TurnStopped.into());
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                    let visible = probe.visible(started.elapsed().as_millis() as u64);
                    let redraw = std::mem::take(&mut dirty) || (visible && !shown);
                    shown |= visible;
                    self.poll_live(model_label, connection, &cancel, 16, redraw, &mut dirty)?;
                    if cancel.load(Ordering::Relaxed) {
                        return Err(TurnStopped.into());
                    }
                }
            })();
            self.screen.active_tool = None;
            self.screen.reset_stream_escape();
            if pending.is_err() {
                probe.cancel();
                cancel.store(true, Ordering::Relaxed);
            }
            Some(pending?)
        };
        self.screen
            .tool_background(&self.history, model_label, root)?;
        if cancel.load(Ordering::Relaxed) || !probe.is_accepted() {
            return Err(TurnStopped.into());
        }
        let sandbox_failed = sandbox.as_ref().is_some_and(Result::is_err);
        let unisolated = direct || sandbox_failed;
        let mode = if direct {
            let reason_line = if direct_reason.trim().is_empty() {
                String::new()
            } else {
                trf!("Причина: {}\n", "Reason: {}\n", direct_reason.trim())
            };
            trf!(
                "{reason_line}Прямой запуск вне песочницы в папке проекта (доступ к файлам, сети, npm/git).",
                "{reason_line}Direct execution outside the sandbox in the project folder (filesystem, network, npm/git access)."
            )
        } else {
            match sandbox.as_ref().expect("sandbox prepared") {
                Ok(ws) if ws.skipped_large() > 0 => trf!(
                    "Изолировано · временная копия{} (пропущено крупных файлов: {})",
                    "Isolated · temporary copy{} (skipped {} large file(s))",
                    if sandbox_network {
                        tr!(" · с интернетом", " · internet on")
                    } else {
                        ""
                    },
                    ws.skipped_large()
                ),
                Ok(_) if sandbox_network => tr!(
                    "Изолировано · временная копия проекта · с интернетом",
                    "Isolated · temporary project copy · internet on"
                )
                .to_owned(),
                Ok(_) => tr!(
                    "Изолировано · временная копия проекта",
                    "Isolated · temporary project copy"
                )
                .to_owned(),
                Err(error) => trf!(
                    "Изоляция недоступна. {}\nГраницы: процесс запускается напрямую с правами пользователя (доступ к файлам и сети).\nКоординатор блокирует записи только внутри этого экземпляра KarryCode.\nОднократный запуск с твоими правами.",
                    "Isolation unavailable. {}\nBoundaries: the process runs directly with your user permissions (filesystem and network access).\nWrite coordination applies only inside this KarryCode instance.\nRun once with your permissions.",
                    isolation_reason(error)
                ),
            }
        };
        let dangers = permissions::dangerous_commands(display_command);
        let missing_dangers: Vec<&permissions::DangerMatch> = dangers
            .iter()
            .filter(|d| {
                !self
                    .state
                    .settings
                    .always_allow_commands
                    .contains(&d.pattern)
            })
            .collect();
        let danger_active = !missing_dangers.is_empty();
        let danger_note = danger_active.then(|| {
            let mut reasons: Vec<&str> = Vec::new();
            for item in &missing_dangers {
                if !reasons.contains(&item.reason) {
                    reasons.push(item.reason);
                }
            }
            let reason = reasons.join("; ");
            trf!(
                "⚠ Потенциально опасная команда: {reason}.\nТребуется явное подтверждение.",
                "⚠ Potentially dangerous command: {reason}.\nExplicit confirmation is required."
            )
        });
        let direct_needs_approval = direct
            && (direct_mode != settings::DirectShellMode::Allow
                || self.screen.permission_mode() == permissions::Mode::Ask);
        let unisolated_needs_approval = sandbox_failed || direct_needs_approval;
        let needs_approval = unisolated_needs_approval
            || self.screen.permission_mode() == permissions::Mode::Ask
            || (danger_active && self.screen.permission_mode() != permissions::Mode::Full);
        let always_label = (danger_active
            && !unisolated_needs_approval
            && self.screen.permission_mode() == permissions::Mode::Auto)
            .then(|| {
                missing_dangers
                    .iter()
                    .map(|d| d.pattern.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            });
        let decision = if needs_approval {
            let title = if unisolated_needs_approval {
                tr!("Запустить без изоляции?", "Run without isolation?")
            } else if danger_active {
                tr!(
                    "Потенциально опасная команда",
                    "Potentially dangerous command"
                )
            } else {
                tr!("Выполнить команду", "Run shell command")
            };
            let header = match &danger_note {
                Some(note) => format!("{note}\n{mode}"),
                None => mode,
            };
            self.screen.review_command_in_turn(
                title,
                &trf!(
                    "{}\nПапка: {}\nЛимит: {} с\n\n{}",
                    "{}\nFolder: {}\nTimeout: {} s\n\n{}",
                    header,
                    crate::folders::display(cwd),
                    timeout,
                    masked_detail
                ),
                always_label.as_deref(),
            )?
        } else {
            ui::ReviewOutcome::Confirm
        };
        if decision == ui::ReviewOutcome::StopTurn {
            return Err(TurnStopped.into());
        }
        if decision == ui::ReviewOutcome::ConfirmAlways && !missing_dangers.is_empty() {
            let mut added = Vec::new();
            for item in &missing_dangers {
                if self
                    .state
                    .settings
                    .always_allow_commands
                    .insert(item.pattern.clone())
                {
                    added.push(item.pattern.as_str());
                }
            }
            if !added.is_empty() && !self.recovery {
                save(self.profile.work.path(), &self.state)?;
                self.profile.save_background()?;
                self.screen.notice(&trf!(
                    "Запомнил «Подтверждать всегда»: {}",
                    "Saved always-allow rule: {}",
                    added.join(", ")
                ));
            }
        }
        let approved = matches!(
            decision,
            ui::ReviewOutcome::Confirm | ui::ReviewOutcome::ConfirmAlways
        );
        if !can_launch_after_probe(&probe, op_key, &cancel, approved) {
            if cancel.load(Ordering::Relaxed) {
                return Err(TurnStopped.into());
            }
            return Ok(if !approved && unisolated {
            tr!(
                "Запуск без изоляции отклонён. Для проверки файлов используй встроенные read, search или glob.",
                "Running without isolation was declined. Use built-in read, search, or glob to inspect project files."
            )
        } else {
            tr!("Команда отклонена пользователем.", "Command declined by user.")
        }
        .into());
        }
        let container = sandbox.and_then(Result::ok);
        #[cfg(windows)]
        let process = {
            if is_shell && let Some(ws) = &container {
                tasks::project_shell(display_command, root, &ws.staged_root())?
            } else {
                process
            }
        };
        // Direct unisolated processes cannot be confined to `cwd` by the OS, so acquire a Global
        // exclusive write lease; isolated temporary copies enter the coordinator only when transferring
        // resulting changes back to the project.
        let _direct_lease = if container.is_none() {
            let Some(lease) = self.screen.wait_for_write_lease(
                &self.history,
                model_label,
                root,
                &self.writes,
                writes::Scope::Global,
                &cancel,
            )?
            else {
                return Err(TurnStopped.into());
            };
            if !can_launch_after_probe(&probe, op_key, &cancel, approved) || !cwd.is_dir() {
                return Err(TurnStopped.into());
            }
            Some(lease)
        } else {
            None
        };
        let (ev_tx, ev_rx) = mpsc::channel::<(events::OpKey, events::CommandEvent)>();
        let sink = tasks::StreamSink {
            key: op_key,
            command: masked_command,
            secrets: secrets.to_vec(),
            sender: ev_tx,
        };
        let mut output = std::thread::scope(|scope| {
            let sandbox = container.as_ref();
            let cancel = cancel.as_ref();
            let relative = relative.as_path();
            let worker = scope.spawn(move || match sandbox {
                Some(workspace) => workspace.execute_streamed(
                    relative,
                    &process,
                    timeout,
                    cancel,
                    sink,
                    sandbox_network,
                ),
                None => tasks::execute_streamed(process, cwd, timeout, cancel, sink),
            });
            self.wait_live(
                model_label,
                connection,
                if is_shell {
                    format!(
                        "{} {}",
                        tr!("Выполняю", "Running"),
                        if cfg!(windows) { "PowerShell" } else { "Bash" }
                    )
                } else {
                    tr!("Выполняю задачу", "Running task").to_owned()
                },
                op_key,
                cancel,
                Some(ev_rx),
                worker,
            )?
        })?;
        let screen = &mut self.screen;
        let baseline = &mut self.baseline;
        let writes = &self.writes;
        let undo = &mut self.batch_undo;
        let undo_baseline = &mut self.undo_baseline;
        // Process tree has been fully terminated and reaped inside `execute_streamed`; release lease now.
        drop(_direct_lease);
        if cancel.load(Ordering::Relaxed) {
            return Err(TurnStopped.into());
        }
        *failed = !output.success;
        let folder = if relative.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            relative.display().to_string()
        };
        let environment = if container.is_some() {
            tr!("Песочница", "Isolated")
        } else {
            tr!("Прямой запуск", "Direct run")
        };
        let mut note = trf!(
            "{environment} · папка {folder} · при каждом запуске папка и окружение задаются заново",
            "{environment} · cwd {folder} · cwd and environment reset on each call"
        );
        if let Some(workspace) = container {
            if !output.success {
                let discarded = workspace
                    .changes()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|change| match change {
                                changes::Change::Create { path, .. }
                                | changes::Change::Replace { path, .. } => {
                                    Some(path.display().to_string())
                                }
                                _ => None,
                            })
                            .take(12)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                note.push_str(tr!(
                    "\nКоманда завершилась с ошибкой. Изменения из копии не перенесены.",
                    "\nCommand failed. Staged changes were not applied."
                ));
                if !discarded.is_empty() {
                    note.push_str(&format!(" {discarded}"));
                }
                return Ok(format!("{note}\n{}", output.text));
            }
            let edits = workspace.changes()?;
            if !edits.is_empty() {
                output.text.push('\n');
                let current = screen.permission_mode();
                let mut merged_base = baseline.clone();
                merged_base.merge_missing_from(workspace.baseline());
                let applied_msg = review_changes(
                    screen,
                    current,
                    &Value::Null,
                    root,
                    edits,
                    writes,
                    &mut merged_base,
                    undo,
                    undo_baseline,
                )?;
                *baseline = merged_base;
                output.text.push_str(&applied_msg);
            }
        }
        Ok(format!("{note}\n{}", output.text))
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn review_changes(
    screen: &mut ui::Screen,
    permissions: permissions::Mode,
    action: &Value,
    directory: &Path,
    items: Vec<changes::Change>,
    writes: &writes::Writes,
    baseline: &mut writes::Baseline,
    undo: &mut Option<changes::Batch>,
    undo_baseline: &mut Option<writes::Baseline>,
) -> Result<String> {
    let destructive = items.iter().any(|change| {
        matches!(
            change,
            changes::Change::Delete { .. }
                | changes::Change::Move { .. }
                | changes::Change::Replace { after: None, .. }
        )
    });
    let mut current_batch = changes::Batch::prepare(directory, items.clone())?;
    let mut effective_base = baseline.clone();
    for file in current_batch.files() {
        effective_base.remember_if_absent(directory, &file.path)?;
    }
    let reason = field(&action["edit"], "reason");
    if permissions == permissions::Mode::Ask
        || destructive && permissions != permissions::Mode::Full
    {
        match screen.review_in_turn(
            tr!("Изменения проекта", "Project changes"),
            &format!("{reason}\n{}", current_batch.preview()),
        )? {
            ui::ReviewOutcome::Confirm | ui::ReviewOutcome::ConfirmAlways => {}
            ui::ReviewOutcome::DeclineStep => {
                return Ok(tr!("Изменения отменены.", "Changes canceled.").into());
            }
            ui::ReviewOutcome::StopTurn => return Err(TurnStopped.into()),
        }
    }
    loop {
        match writes.apply(&effective_base, &current_batch) {
            Ok(applied) => {
                let counts = current_batch.line_counts();
                let _ = baseline.record_batch_after(&current_batch);
                let mut post_undo_base = writes::Baseline::default();
                let _ = post_undo_base.record_batch_after(&current_batch);
                screen.record_applied_batch(&applied);
                *undo = Some(applied);
                *undo_baseline = Some(post_undo_base);
                let total_plus: usize = counts.iter().map(|(_, p, _)| *p).sum();
                let total_minus: usize = counts.iter().map(|(_, _, m)| *m).sum();
                return Ok(trf!(
                    "Изменения применены ({} файл., +{total_plus} -{total_minus}).",
                    "Changes applied ({} file(s), +{total_plus} -{total_minus}).",
                    counts.len()
                ));
            }
            Err(error) => {
                let Some(conflict) = error.downcast_ref::<writes::Conflict>().cloned() else {
                    return Err(error);
                };
                // Never silently overwrite on version conflict, even in Full Access.
                loop {
                    match screen.resolve_conflict(&conflict)? {
                        ui::ConflictAction::Compare => {
                            screen.report(
                                tr!("Сравнение трёх версий", "Three-way comparison"),
                                &conflict.three_way_preview(),
                            )?;
                        }
                        ui::ConflictAction::Refresh => {
                            let mut refreshed_base = baseline.clone();
                            for file in current_batch.files() {
                                refreshed_base.remember(directory, &file.path)?;
                            }
                            let refreshed_batch = match changes::Batch::prepare(
                                directory,
                                items.clone(),
                            ) {
                                Ok(batch) => batch,
                                Err(prep_err) => {
                                    return Ok(trf!(
                                        "Не удалось обновить правку поверх новой версии файла: {prep_err}. Прочитай файл заново и подготовь новую правку.",
                                        "Could not refresh the edit onto the newer file version: {prep_err}. Re-read the file and propose an updated edit."
                                    ));
                                }
                            };
                            match screen.review_in_turn(
                                tr!("Подтвердить обновлённую правку", "Confirm refreshed edit"),
                                &format!("{reason}\n{}", refreshed_batch.preview()),
                            )? {
                                ui::ReviewOutcome::Confirm | ui::ReviewOutcome::ConfirmAlways => {}
                                ui::ReviewOutcome::DeclineStep => {
                                    return Ok(tr!(
                                        "Обновлённая правка отменена.",
                                        "Refreshed edit canceled."
                                    )
                                    .into());
                                }
                                ui::ReviewOutcome::StopTurn => return Err(TurnStopped.into()),
                            }
                            current_batch = refreshed_batch;
                            effective_base = refreshed_base;
                            break;
                        }
                        ui::ConflictAction::StopTurn => return Err(TurnStopped.into()),
                        ui::ConflictAction::Cancel => {
                            return Ok(trf!(
                                "Правка отменена из-за конфликта версий ({}). Прочитай актуальный файл перед повторной правкой.",
                                "Edit canceled due to a version conflict ({}). Read the current file before editing again.",
                                conflict.path.display()
                            ));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;
    use std::sync::{Arc, Barrier, atomic::AtomicUsize};

    #[test]
    fn repeated_failure_guidance_is_only_sent_to_model() {
        let mut errors = Vec::new();
        let mut previous = None;
        assert_eq!(
            record_tool_failure(&mut errors, &mut previous, "read", "failure"),
            "failure"
        );
        assert!(
            record_tool_failure(&mut errors, &mut previous, "read", "failure")
                .contains("change approach")
        );
        assert_eq!(errors, ["failure"]);
        assert_eq!(
            record_tool_failure(&mut errors, &mut previous, "list", "other"),
            "other"
        );
        assert_eq!(errors, ["failure", "other"]);
    }

    #[test]
    fn tui12_06_instant_slow_and_uninterruptible_probe_never_launches_after_cancel() {
        let launches = Arc::new(AtomicUsize::new(0));
        let key = events::OpKey {
            session: 42,
            turn: 1,
            op: 1,
        };

        // 1. Instant success (< 300ms): not shown, accepted, still gated by approval
        let mut p1 = events::Probe::new(key);
        let c1 = AtomicBool::new(false);
        assert!(!p1.visible(50));
        assert!(p1.accept(key));
        // Ask mode declined -> 0 launches
        if can_launch_after_probe(&p1, key, &c1, false) {
            launches.fetch_add(1, Ordering::SeqCst);
        }
        assert_eq!(launches.load(Ordering::SeqCst), 0);
        // Approved -> 1 launch
        if can_launch_after_probe(&p1, key, &c1, true) {
            launches.fetch_add(1, Ordering::SeqCst);
        }
        assert_eq!(launches.load(Ordering::SeqCst), 1);

        // 2. Slow failure (> 300ms): visible status, non-isolated declined -> 0 new launches
        let k2 = events::OpKey { op: 2, ..key };
        let mut p2 = events::Probe::new(k2);
        let c2 = AtomicBool::new(false);
        assert!(p2.visible(350));
        assert!(p2.accept(k2));
        if can_launch_after_probe(&p2, k2, &c2, false) {
            launches.fetch_add(1, Ordering::SeqCst);
        }
        assert_eq!(launches.load(Ordering::SeqCst), 1);

        // 3. Uninterruptible background probe cancelled via Esc -> late result ignored, 0 new launches
        let k3 = events::OpKey { op: 3, ..key };
        let mut p3 = events::Probe::new(k3);
        let c3 = Arc::new(AtomicBool::new(false));
        let barrier = Arc::new(Barrier::new(2));
        let (tx, rx) = mpsc::channel();
        let b_bg = Arc::clone(&barrier);
        let worker = std::thread::spawn(move || {
            // Simulates an uninterruptible OS call that finishes after cancel
            b_bg.wait();
            let _ = tx.send((k3, Ok::<(), &str>(())));
        });
        assert!(p3.visible(310));
        p3.cancel();
        c3.store(true, Ordering::Relaxed);
        assert!(!p3.visible(400));
        // Release the uninterruptible probe after cancel
        barrier.wait();
        let (late_key, _late_res) = rx.recv().unwrap();
        let accepted = p3.accept(late_key);
        assert!(!accepted);
        if accepted && can_launch_after_probe(&p3, k3, &c3, true) {
            launches.fetch_add(1, Ordering::SeqCst);
        }
        worker.join().unwrap();
        assert_eq!(launches.load(Ordering::SeqCst), 1);

        // 4. Stale/mismatched key from another turn -> rejected, 0 new launches
        let k4 = events::OpKey { op: 4, ..key };
        let mut p4 = events::Probe::new(k4);
        let c4 = AtomicBool::new(false);
        let stale = events::OpKey { turn: 0, ..k4 };
        assert!(!p4.accept(stale));
        if can_launch_after_probe(&p4, k4, &c4, true) {
            launches.fetch_add(1, Ordering::SeqCst);
        }
        assert_eq!(launches.load(Ordering::SeqCst), 1);
    }
}

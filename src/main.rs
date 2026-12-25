macro_rules! tr {
    ($ru:literal, $en:literal) => {
        crate::language::translate($ru, $en)
    };
}

macro_rules! trf {
    ($ru:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        if crate::language::custom() {
            crate::language::format_translation($en, crate::language::translate($ru, $en), format!($en $(, $arg)*))
        } else if crate::language::english() {
            format!($en $(, $arg)*)
        } else {
            format!($ru $(, $arg)*)
        }
    };
}

mod cli;
mod folders;
mod identity;
mod language;
mod native;
mod platform;
mod profile;
mod recent;
mod safe_files;
mod vault;

use anyhow::{Context, Result, ensure};
use std::{
    env, fs,
    io::{self, IsTerminal, Read, Write},
    process::ExitCode,
};

pub(crate) const RELEASE_VERSION: &str =
    if matches!(env!("CARGO_PKG_VERSION_PATCH").as_bytes(), b"0") {
        if env!("CARGO_PKG_VERSION_PRE").is_empty() {
            concat!(
                env!("CARGO_PKG_VERSION_MAJOR"),
                ".",
                env!("CARGO_PKG_VERSION_MINOR")
            )
        } else {
            concat!(
                env!("CARGO_PKG_VERSION_MAJOR"),
                ".",
                env!("CARGO_PKG_VERSION_MINOR"),
                "-",
                env!("CARGO_PKG_VERSION_PRE")
            )
        }
    } else {
        env!("CARGO_PKG_VERSION")
    };

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("KarryCode CLI: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    if env::args_os().len() == 2
        && env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == native::extensions::WORKER)
    {
        return native::extensions::worker();
    }
    if env::args_os().nth(1).is_some_and(|s| s == "plugin") {
        return native::plugin_cli(env::args().skip(2).collect());
    }
    let (folder, print, mode) = match cli::parse(env::args_os().skip(1))? {
        cli::Command::Help => {
            println!(
                "KarryCode CLI {}\nAI coding in your terminal.\n\n{}",
                RELEASE_VERSION,
                cli::USAGE
            );
            return Ok(());
        }
        cli::Command::Version => {
            println!("KarryCode CLI {RELEASE_VERSION}");
            return Ok(());
        }
        cli::Command::Run {
            folder,
            print,
            safe_ui,
            safe,
        } => {
            let mode = if safe {
                native::Launch::Recovery
            } else if safe_ui {
                native::Launch::BuiltinUi
            } else {
                native::Launch::Normal
            };
            (folder, print, mode)
        }
    };
    let interactive = print.is_none() && io::stdin().is_terminal() && io::stdout().is_terminal();
    let result = launch(folder, print, mode, interactive);
    if interactive && let Err(error) = &result {
        if error.is::<native::StartupError>() || mode.recovery() {
            eprintln!("KarryCode CLI: {error:#}");
            if let Ok(root) = platform::app_dir() {
                eprintln!(
                    "{}",
                    trf!("Папка профиля · {}", "Profile folder · {}", root.display())
                );
            }
            let _ = prompt(tr!(
                "Аварийная консоль. Проверь путь к проекту и доступ к профилю. Enter — закрыть. ",
                "Recovery console. Check the project path and access to the profile. Press Enter to close. "
            ));
            return Ok(());
        }
        eprintln!(
            "{}",
            tr!(
                "Для следующего запуска используй karrycode --safe.",
                "Use karrycode --safe for the next launch."
            )
        );
    }
    result
}

fn launch(
    folder: Option<std::path::PathBuf>,
    print: Option<cli::Task>,
    mode: native::Launch,
    interactive: bool,
) -> Result<()> {
    let root = platform::app_dir().map_err(native::StartupError)?;
    language::load(&root);
    platform::require_standard_user()?;
    let task = match print {
        Some(cli::Task::Text(text)) => Some(cli::task_text(&text)?),
        Some(cli::Task::Stdin) => {
            let mut text = String::new();
            io::stdin().read_to_string(&mut text).context(tr!(
                "Не удалось прочитать задачу из stdin",
                "Could not read the task from stdin"
            ))?;
            Some(cli::task_text(&text)?)
        }
        None => {
            ensure!(
                io::stdin().is_terminal() && io::stdout().is_terminal(),
                tr!(
                    "Открой KarryCode в интерактивном терминале или передай задачу через -p.",
                    "Open KarryCode in an interactive terminal, or pass a task with -p."
                )
            );
            None
        }
    };
    let (root, mut workspace) =
        open_paths(root, folder, task.is_some(), mode).map_err(native::StartupError)?;
    let mut profile = if mode.recovery() {
        profile::Profile::open_existing(&root)
    } else {
        profile::Profile::open(&root, task.is_none())
    }
    .map_err(native::StartupError)?;
    if task.is_none() && !mode.recovery() {
        profile.recent.remember(&root, &workspace);
    }
    let mut session = native::run(&mut profile, &root, &mut workspace, task, mode);
    let mut recovered = mode.recovery();
    if interactive
        && !recovered
        && let Err(error) = &session
        && error.is::<native::StartupError>()
    {
        eprintln!(
            "{}",
            trf!(
                "Ошибка запуска · {error:#}\nОткрываю безопасный режим.",
                "Startup error · {error:#}\nOpening recovery mode."
            )
        );
        recovered = true;
        session = native::run(
            &mut profile,
            &root,
            &mut workspace,
            None,
            native::Launch::Recovery,
        );
    }
    let saved = if session.is_ok() && !recovered {
        profile.save()
    } else {
        Ok(())
    };
    let closed = profile.close();
    session.and(saved).and(closed)
}

fn open_paths(
    root: std::path::PathBuf,
    folder: Option<std::path::PathBuf>,
    headless: bool,
    mode: native::Launch,
) -> Result<(std::path::PathBuf, std::path::PathBuf)> {
    let workspace = match folder {
        Some(folder) => folder,
        None => env::current_dir()?,
    }
    .canonicalize()
    .context(tr!(
        "Не удалось открыть папку проекта",
        "Could not open the project folder"
    ))?;
    ensure!(
        workspace.is_dir(),
        tr!("Укажи папку проекта.", "Specify a project folder.")
    );
    if mode.recovery() {
        ensure!(
            root.join("profile-id.json").is_file(),
            tr!(
                "Сохранённый профиль не найден.",
                "No saved profile was found."
            )
        );
    } else {
        fs::create_dir_all(&root)?;
    }
    ensure!(
        !safe_files::is_link(&fs::symlink_metadata(&root)?),
        tr!(
            "Каталог профиля является ссылкой.",
            "The profile directory is a link."
        )
    );
    platform::protect(&root)?;
    let root = root.canonicalize()?;
    ensure!(
        !workspace.starts_with(&root),
        tr!(
            "Выбери папку проекта вне профиля KarryCode.",
            "Choose a project folder outside the KarryCode profile."
        )
    );
    ensure!(
        !headless || root.join("profile-id.json").exists(),
        "{}",
        setup_first()
    );
    if !mode.recovery()
        && !root.join("profile-id.json").exists()
        && let Err(error) = identity::init(&root)
        && !root.join("profile-id.json").exists()
    {
        return Err(error);
    }
    Ok((root, workspace))
}

pub(crate) fn setup_first() -> &'static str {
    tr!(
        "Провайдер и модель не настроены. Сначала запусти karrycode интерактивно и выбери их.",
        "No provider and model are set up. Run karrycode interactively first to choose them."
    )
}

fn prompt(message: &str) -> Result<Option<String>> {
    print!("{message}");
    io::stdout().flush()?;
    let mut input = String::new();
    if io::stdin().read_line(&mut input)? == 0 {
        return Ok(None);
    }
    Ok(Some(input.trim().to_owned()))
}

pub fn ask(message: &str) -> Result<String> {
    prompt(message)?.context(tr!("Ввод закрыт", "Input closed"))
}

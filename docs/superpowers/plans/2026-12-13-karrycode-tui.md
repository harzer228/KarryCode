# KarryCode TUI Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Перенести утверждённый макет №12 в рабочий терминал KarryCode, исправить три исходные жалобы, сохранить привычные функции и дать нескольким сессиям безопасно работать в одном проекте.

**Architecture:** Существующий Rust-агент остаётся основой. Один владелец терминала, профиля и активных панелей принимает адресованные события, строит кадр и карту кликов из одних координат. Вкладки независимо читают проект и готовят предложения, а перед записью общий координатор проверяет исходные версии файлов.

**Tech Stack:** Rust 2024, Crossterm 0.29, unicode-width 0.2, serde, serde_json, tempfile, sha2, diffy, каналы std, Windows ConPTY и Linux PTY.

**Spec:** [Утверждённый терминал №12](../specs/2026-12-13-karrycode-terminal-design.md) · [Карта старых функций и решений](2026-12-13-karrycode-tui-compatibility.md). Читать вместе. Исходная точка `0dc47e4`, рабочий код `c1ba217`, прежний тег `v1.2-beta`.

[Порядок работ](#stages) · [Сравнение трёх CLI](#comparison) · [Проверка результата](#stage-6)

## Global Constraints

- Только консоль. Windows Terminal с PowerShell, Ubuntu и Arch Linux. Русский и английский. Минимальный Rust 1.89, закреплённый 1.100.0. Существующий рендер Crossterm, без переписывания на другом UI-фреймворке.
- Шрифт и масштаб терминала 100%. Фон `#141619`, поверхность `#1D2025`, текст `#E1E5EB`, вторичный `#A3ACB9`, фокус `#AFCCF7`, рамка `#71869F`, ввод `#181C21`, его текст `#F2F5FA`, настройки `#20262E`, линия `#343F4E`, вложения и режим `#2C3643`. Сохранить явно выбранные темы и пакеты.
- Одна строка вкладок. Без шапки по умолчанию, меток «K.», «Агент», «Разрешения» и «Отправить» в обычном вводе. Особые режимы «План», «Только чат», «Восстановление» видны. Никаких значений контекста и статистики из демо.
- Везде `Ask`, `Auto`, `Full Access` и `Access mode`, описания локализованы. Сохранить `ask/auto/full` в данных, текущий выбор и исходное значение `Auto`. Доступ за пределы изоляции требует отдельного согласия.
- Сохранить функции из карты, локальных провайдеров, старые профили, расширения, `--safe`, `--safe-ui`, `-p` и `--print`. Не ставить обновление в PATH, не менять настройки терминала и не публиковать релиз в рамках плана.
- Действия мыши и клавиатуры используют одинаковые проверки. Возврат из панели восстанавливает черновик, каретку, выделение и точку чтения. Отдельная сессия не получает чужой доступ.
- В тестах только временные каталоги, синтетические данные и локальный провайдер без реальных ключей. Не передавать на экран секреты, сырые рассуждения, управляющие последовательности провайдера и байты изображений.

## Review Focus

1. Вставка `@` рядом с кириллицей, составным символом и эмодзи не открывает файл и не сдвигает удаление. `tui12_03_middle`.
2. У одинаковых имён модели на двух подключениях разные уровни. Правка во время ответа не меняет уже отправленный ход. `tui12_05_frozen`.
3. Нажатие до изменения размера и отпускание над кнопкой подтверждения после него не даёт разрешения. `tui12_07_stale`.
4. Секрет, символ UTF-8 и управляющая последовательность, разрезанные между чтениями, не портят вывод и не попадают в журнал. `tui12_13_split`.
5. Если между чтением и применением кто-то изменил второй файл пакета через другое имя, первый файл не трогать. `tui12_17_alias`.

---

<a id="stages"></a>

## Как принимать работу

| Очередь | Что можно проверить самому | Условие перехода |
| --- | --- | --- |
| [1–2. Совместимость](#stage-1) | Найти старую функцию по прежнему имени, открыть и вернуться | Есть проверяемый маршрут для всех 35 имён, включая 29 из 1.2. |
| [3–6. Исправления](#stage-2) | Вставить лог, приложить файл, выключить уровень, остановить проверку | Нет потери текста, запроса с запрещённым уровнем и старта после отмены. |
| [7–11. Основной экран](#stage-3) | Поработать мышью и клавишами в [Обзоре](../specs/karrycode-terminal/overview.png) и [Ленте](../specs/karrycode-terminal/feed.png) | Видны ввод и режим, быстрые действия работают, старые формы доступны. |
| [12–14. Ответы](#stage-4) | [Раскрыть инструменты](../specs/karrycode-terminal/details.png), увидеть работающую команду и ответить на вопросы | Первый вывод виден до выхода процесса. Вопросы не уносят черновик. |
| [15–19. Вкладки](#stage-5) | Менять проект в двух сессиях, [сравнить конфликт](../specs/karrycode-terminal/compare.png) | Независимые файлы проходят. Устаревший пакет не записывает ни одного файла. |
| [20. Приёмка](#stage-6) | Повторить один сценарий в трёх CLI, проверить перенос профиля и отзывчивость | Для каждого результата есть запись измерения, причина пропуска или конкретный дефект. |

Сначала показать рабочую сборку с тремя исправлениями после задачи 6, затем целый экран после 14. Параллельную запись открывать только после 17 и 18. Каждая задача даёт отдельно проверяемое изменение. Если тест данных, согласия или отмены падает, следующий зависимый этап не включать.

<a id="comparison"></a>

### Проверка удобства рядом с другими CLI

Ориентиры из исследования — OpenCode CLI 2.4.5 и Claude Code CLI 2.1.333. Зафиксированы версии, справка, определения команд и примеры из макета. Сравнительных замеров живого ввода ещё нет. Снова записать версии перед приёмкой. Сравнивать только TUI. Использовать одинаковый пустой проект со стендовыми файлами, язык, размеры 120×30 и 80×24, локальный ответ и подготовленный профиль. Сделать по три прохода мышью и клавишами, менять порядок приложений. Одно сочетание или клик считается одним действием. Переходы по списку считать отдельно, искомый элемент в тесте уже виден. Для недоступной возможности указать причину, а не нулевую стоимость.

| Начало и цель | Цель KarryCode | Что фиксировать у всех трёх |
| --- | --- | --- |
| Из ленты открыть команды и вернуться | `Ctrl+P`, `Esc`, 2 действия | Видна ли строка ввода, сохранился ли черновик |
| Сменить модель или усилие на видимый пункт | 2 клика. С клавиатуры открыть и принять плюс перемещение | Действия, область сохранения, фактическое значение в запросе |
| Узнать текущий доступ, открыть варианты | 0 и 1 | Нужен ли промежуточный экран, есть ли отдельное согласие |
| Спрятать обзор или перейти на соседнюю вкладку | По 1 | Сохранилась ли позиция и продолжился ли ответ |
| Проверить ход команды и её результат | 0 при запуске, 1 для повторного открытия её вывода в списке | Первый фрагмент до завершения, код, время и доступ к ошибке |
| Убрать одно вложение в середине | 1 клик | Соседний текст и другие файлы остались |
| Ответить на три вопроса с готовыми вариантами | 3 цифры и 1 подтверждение | Можно ли изменить один ответ без повтора остальных |
| Прервать ответ и продолжить | 2 Esc и 1 действие на «Продолжить» | Повторная запись, потеря ввода, остановка не той вкладки |

Для каждого общего сценария сравнить с более коротким из двух доступных маршрутов. Если KarryCode требует лишний переход, убрать причину или записать обоснование для обязательного согласия. Заявлять равенство только для пройденных сценариев.

### Границы изменений

Все пути ниже указаны относительно корня репозитория. Под `src/native/` отдельные модули отвечают за следующие части.

| Добавить | Связать с существующими файлами |
| --- | --- |
| `catalog.rs` | `commands.rs`, `permissions.rs`, `agent.rs`, `turn.rs`, `ui.rs` — каталог, видимость и маршруты |
| `draft.rs`, `media.rs` | `files.rs`, `project_tools.rs`, `provider/request.rs`, `ui/selection.rs` — части сообщения, чтение и вложения |
| `effort.rs`, `events.rs` | `models.rs`, `model_config.rs`, `ui/models.rs`, `actions.rs` — эффективная модель и адрес операции |
| `ui/layout.rs`, `ui/input.rs`, `ui/picker.rs`, `ui/overview.rs` | `ui.rs`, `ui/render.rs`, `ui/theme.rs`, `appearance.rs`, `settings.rs` — кадр, фокус, панели и обзор |
| `ui/details.rs`, `output.rs`, `questions.rs` | `tools.rs`, `provider/stream.rs`, `tasks.rs`, `sandbox.rs`, `sandbox/windows.rs` — история действий, вывод, уточнения |
| `tabs.rs`, `runtime.rs`, `writes.rs` | `src/native.rs`, `agent.rs`, `changes.rs`, `extensions.rs`, `subagents.rs` — состояние сессий, события и запись |
| `benchmarks/tui_scenarios.py`, `benchmarks/tui.md` в корне | `benchmarks/windows_cli.py`, `README.md`, `docs/README.ru.md`, `.github/workflows/ci.yml` — тесты реального терминала и результаты |

Строки относятся к `0dc47e4`. После перемещения кода искать функцию по имени. Объявлять каждый новый модуль в родителе. `src/native/ui/legacy_tests.rs` содержит независимый перечень входов старого TUI. Rust-проверки помещать в `#[cfg(test)]` рядом с кодом, кроме указанного общего теста. Для нового модуля сначала объявить его и поместить тест, затем получить ошибку отсутствующего символа. Запуск с нулём найденных тестов не засчитывать. Нужные импорты в тестах брать из родительского модуля и `crate::native`. Новые методы, которые появятся в нескольких задачах, объявлять с минимальной видимостью внутри `crate::native`. Использовать `anyhow::Result`, если не указан иной тип. Перед каждым локальным коммитом просматривать `git diff --cached --check` и состав индекса, отделять посторонние правки. Команды коммитов ниже относятся к будущей реализации.

<a id="stage-1"></a>

## Этап I. Исходная версия и совместимость

До правок сверить `git status --short --branch`, `Get-Command karrycode -All` и `karrycode --version`. В текущем окружении системная команда показывала 1.2-beta, проект — 1.3.0-beta. Если в каталоге закреплённого комплекта отсутствует rustc, перед запуском rustup, rustc и cargo напрямую проверить `& "$HOME\.rustup\toolchains\stable-x86_64-pc-windows-msvc\bin\rustc.exe" --version`. Только при точном 1.100.0 можно задать `$env:RUSTUP_TOOLCHAIN = 'stable'` на этот процесс. Проверить `rustc --version` и `cargo --version`. Не менять глобальную версию.

- [ ] Снять исходные результаты `cargo test --locked` и `cargo build --release --locked`. Записать хеш, версии и возможные сбои до правок. Исполняемый файл дальше указывать полным путём. Для Windows скопировать чистую сборку в `target/tui-before.exe`, если имя свободно.
- [ ] В отдельном временном профиле воспроизвести на обеих версиях ввод `@src` как текста, выбор папки, файла 65 КиБ и PNG, выключение всех уровней, смену проекта и проверку изоляции. Для каждого случая сохранить действие, экран без ключей, тело локального запроса без секретов и факт запуска процесса. Пометить невоспроизведённые случаи. Скриншот сам по себе не доказывает первопричину.

### Task 1: Зафиксировать старые маршруты и обнаруживать расхождения

**Files:**
- Create: `src/native/ui/legacy_tests.rs`
- Modify: `src/native/ui.rs:48-204,3947-3968`
- Test: `src/native/ui/legacy_tests.rs`

**Interfaces:**
- Consumes: `ui::commands()`, `agent::recovery_allows(command: &str) -> bool` и два списка из Git.
- Produces: `legacy_tests::ENTRIES: [&str; 35]`, независимый перечень входов, и `ui::resolves(name: &str) -> bool` для проверки имени.

- [ ] **1.** Подключить `#[cfg(test)] mod legacy_tests` в `ui.rs`. В `src/native/ui/legacy_tests.rs` объявить `const ENTRIES: [&str; 35]` и добавить тест.

```rust
const ENTRIES: [&str; 35] = [
    "/theme", "/agents", "/continue", "/header", "/project", "/browser", "/cd",
    "/setting", "/tools", "/search", "/permissions", "/provider", "/model", "/skills",
    "/mcp", "/plan", "/diagnose", "/code", "/sessions", "/new", "/temporary",
    "/clear", "/undo", "/status", "/reasoning", "/init", "/help", "/quit",
    "/exit", "/tasks", "/config", "/creator", "/extensions", "/panels", "/compact",
];

#[test]
fn tui12_01_old_paths() {
    assert_eq!(ENTRIES.len(), 35);
    for name in ENTRIES { assert!(super::resolves(name), "{name}"); }
    for name in ["/providers", "/models", "/web"] { assert!(super::resolves(name)); }
    assert!(!super::resolves("/__desktop_stop"));
    assert!(!super::resolves("/conflict"));
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_01_`. До правки нет `resolves`.
- [ ] **3.** Защитить перечень от случайных дубликатов проверкой `assert_eq!(ENTRIES.into_iter().collect::<std::collections::BTreeSet<_>>().len(), 35)`.
- [ ] **4.** В `ui.rs` добавить тестовую `resolves` поверх текущих имён и распознаваемых псевдонимов. Запретить служебные входы. В задаче 2 направить её к настоящему каталогу.
- [ ] **5.** Сравнить `git show v1.2-beta:src/native/ui.rs` и `git show 0dc47e4:src/native/ui.rs`. В `ENTRIES` первые 29 соответствуют тегу, оставшиеся шесть соответствуют дополнениям ветки.
- [ ] **6.** Повторить `cargo test --locked --bin karrycode tui12_01_`. Все выбранные тесты проходят.
- [ ] **7.** Сохранить проверенное изменение.

```sh
git add -- src/native/ui/legacy_tests.rs src/native/ui.rs
git commit -m "test: pin legacy terminal entry points"
```

### Task 2: Один каталог для поиска, справки, ввода и панелей

**Files:**
- Create: `src/native/catalog.rs`
- Modify: `src/native.rs:12-44`, `src/native/ui.rs:48-204,863-877,1349-1384,3854-3945`, `src/native/agent.rs:375-413,663-670`, `src/native/commands.rs:12-26,334-364,946-964`, `src/native/turn.rs:156-239`, `src/native/permissions.rs:27-62`, `src/native/appearance.rs:183-194`
- Test: `src/native/catalog.rs`, `src/native/ui/legacy_tests.rs`

**Interfaces:**
- Consumes: `ui::resolves(name: &str) -> bool`, `permissions::plan_allows_command(command: &str) -> bool`, `agent::recovery_allows(command: &str) -> bool`.
- Produces: `catalog::parse(line: &str) -> Option<(&'static str, &str)>`, `catalog::find(query: &str, scope: Scope) -> Vec<Entry>`. `Scope` хранит режим, источник и доступные команды. `Entry` содержит key, aliases, category, label, hint и клавишу.

- [ ] **1.** Добавить проверку в `src/native/catalog.rs`.

```rust
#[test]
fn tui12_02_routes() {
    assert_eq!(parse("/quit"), Some(("/exit", "")));
    assert_eq!(parse("/cd Папка A"), Some(("/cd", "Папка A")));
    assert_eq!(parse("/settings"), Some(("/setting", "")));
    assert_eq!(find("/quit", Scope::normal()).len(), 1);
    assert!(find("/mcp", Scope::recovery()).is_empty());
    assert!(parse("/modelX").is_none());
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_02_`. До правки нет `parse` и `find`.
- [ ] **3.** В `catalog.rs` перенести имена и подсказки из `commands()`. Реализовать `Scope::normal() -> Scope` и `Scope::recovery() -> Scope`. Один результат на действие, точное имя выше префикса, затем совпадения описаний RU/EN. Нормализовать только имя. Псевдонимы из карты остаются доступны.
- [ ] **4.** Перевести `ui::resolves`, справку, обычный и потоковый ввод, `/status` и `/panels` на каталог. Сохранить особые аргументы и собственные обработчики. Не показывать заблокированную функцию активной. Повторить проверку при запуске. Панели сохраняют собственный разрешённый список.
- [ ] **5.** Проверить для каждого имени из `ENTRIES` и каждого аргумента из карты конечное действие через тестовую `catalog::route_for_test(line: &str, scope: Scope) -> Option<&'static str>`, использующую тот же разбор и фильтрацию без запуска. Для `--safe` разрешить только help, status, clear, continue, exit и его псевдоним quit. Для плана сохранить действующие ограничения. Не принимать неизвестную строку за известную команду.
- [ ] **6.** Повторить `cargo test --locked --bin karrycode tui12_02_`. Зелёные маршруты. Повторить `cargo test --locked tui12_01_` и убедиться, что проверены все прежние имена.
- [ ] **7.** Сохранить проверенное изменение.

```sh
git add -- src/native/catalog.rs src/native.rs src/native/ui.rs src/native/agent.rs src/native/commands.rs src/native/turn.rs src/native/permissions.rs src/native/appearance.rs src/native/ui/legacy_tests.rs
git commit -m "refactor: route terminal commands through one catalog"
```

<a id="stage-2"></a>

## Этап II. Три ошибки до переделки экрана

### Task 3: Сохранить порядок вставок и редактировать черновик без потерь

**Files:**
- Create: `src/native/draft.rs`
- Modify: `src/native.rs:12-44`, `src/native/ui.rs:241-469,603-645,878-1104,1139-1294,1369-1384`, `src/native/agent.rs:298-322,539-590`, `src/native/files.rs:76-137`, `Cargo.toml:8-27`, `Cargo.lock:1-5`
- Test: `src/native/draft.rs`, `src/native/ui.rs:4108-4206`

**Interfaces:**
- Consumes: `ui::Editor`, `files::attach_files` для прежнего `-p` и явный выбор из `Screen::complete`.
- Produces: `Draft::default() -> Draft`, `Draft::insert(&mut self, text: &str)`, `paste(&mut self, text: &str)`, `left(&mut self)`, `backspace(&mut self)`, `plain(&self) -> String`, `chips(&self) -> usize`. Упорядоченный `Vec<Part>`, каретка по границам графем и элементов.

- [ ] **1.** Добавить проверку в `src/native/draft.rs`.

```rust
#[test]
fn tui12_03_middle() {
    let mut d = Draft::default();
    d.insert("яе\u{301}👩‍💻");
    d.left();
    d.paste(&"@x\n".repeat(8));
    assert_eq!(d.chips(), 1);
    assert!(d.plain().starts_with("яе\u{301}@x\n"));
    d.backspace();
    d.paste("@file");
    assert_eq!((d.plain(), d.chips()), ("яе\u{301}@file👩‍💻".into(), 0));
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_03_`. До правки тип `Draft` отсутствует.
- [ ] **3.** Для графем добавить `unicode-segmentation` совместимой с Rust 1.89 версии и обновить только затронутые записи Cargo.lock. Ширину считать `unicode-width` по графеме. В `draft.rs` различить Text, Paste, File, Reference и Image. Пути добавлять только явным выбором, большие вставки хранить в точке ввода. Проверить 2047/2048 байт и 7/8 строк.
- [ ] **4.** Заменить в `Screen` параллельные списки pastes, submitted_pastes и строковую очередь черновиком. Использовать его для вставки, редактирования середины, истории, Ctrl+U/K/W, переноса, отмены и ошибки. Формы секретов по-прежнему используют отдельный Editor. Не хранить секреты в истории.
- [ ] **5.** В интерактивном `Agent::user_message` передавать части напрямую. Никогда не искать пути в собранном тексте. Без события Paste требовать явное принятие пункта `@`. При вставке `/clear` не выполнять её. Сохранить ручные ссылки и `/skill` для сценариев `-p`, исключить файловую подстановку в `--safe`.
- [ ] **6.** Повторить `cargo test --locked --bin karrycode tui12_03_`. Все выбранные тесты проходят.
- [ ] **7.** Сохранить проверенное изменение.

```sh
git add -- src/native/draft.rs src/native.rs src/native/ui.rs src/native/agent.rs src/native/files.rs Cargo.toml Cargo.lock
git commit -m "fix: preserve pasted text and inline attachments at the caret"
```

### Task 4: Различить папку, файл и ошибку. Читать большие файлы частями

**Files:**
- Modify: `src/native/draft.rs`, `src/native/files.rs:10-200`, `src/native/project_tools.rs:6-52,68-122`, `src/native/agent.rs:539-590`, `src/native/ui.rs:1349-1384`, `src/native/tools.rs:196-220`, `src/native/actions.rs:20-149`, `src/native/provider/request.rs:296-381`
- Test: `src/native/files.rs`, `src/native/project_tools.rs`

**Interfaces:**
- Consumes: `Draft`, `files::safe_path(root: &Path, relative: &str) -> Result<PathBuf>`, `project_tools::read(root: &Path, arguments: &Value) -> Result<String>`.
- Produces: `files::inspect(root: &Path, rel: &str) -> Result<Kind>`, `Kind::{Directory,Text,Large(u64),Image}`. `draft::prepare(root: &Path, draft: &Draft, tools: bool) -> Result<Prepared>` с текстом, отображением и порядком частей.

- [ ] **1.** Добавить проверку в `src/native/files.rs`.

```rust
#[test]
fn tui12_04_range() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    std::fs::write(root.join("a"), "x".repeat(65536))?;
    assert_eq!(inspect(root, "a")?, Kind::Text);
    std::fs::write(root.join("a"), "я\n".repeat(24000))?;
    assert_eq!(inspect(root, "a")?, Kind::Large(72000));
    let args = serde_json::json!({"path":"a","offset":23999,"limit":1});
    assert_eq!(crate::native::project_tools::read(root, &args)?, "24000: я");
    Ok(())
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_04_`. До правки нет `inspect`, а чтение до выделения диапазона отклоняет файл.
- [ ] **3.** В `files.rs` различить папку, отсутствие, запрет, защищённый путь, NUL, не-UTF-8, неизвестный формат и размер. Открывать папку внутри выбора. Для UTF-8 ≤64 КиБ оставить недоверенный JSON. Свыше 64 КиБ предлагать относительный путь с размером или отрывок без инструментов. Повторно проверять границы и ссылки перед каждым чтением.
- [ ] **4.** В `project_tools.rs` для диапазона читать через ограниченный буфер до выделения страницы. Оставить смещение 0…100000, лимит 1…2000 строк, 1…12 файлов, 6 КиБ видимой части и ограничение результата 1 МиБ. Огромная строка не должна требовать буфер размера файла. Указывать усечение и следующий доступный диапазон. Обычный `read_file` не расширять.
- [ ] **5.** В `draft::prepare` проверить реальный текст после JSON-экранирования и упаковки ≤512 КиБ. В запросе повторить проверку сериализованной текстовой части именно этого сообщения и действующего бюджета модели. При отказе сохранить полный черновик до удаления проблемной части. Добавить проверки 524288/524289 байт, кавычек, двух файлов с одной ошибкой и запрещённой ссылки.
- [ ] **6.** Повторить `cargo test --locked --bin karrycode tui12_04_`. Все выбранные тесты проходят.
- [ ] **7.** Сохранить проверенное изменение.

```sh
git add -- src/native/draft.rs src/native/files.rs src/native/project_tools.rs src/native/agent.rs src/native/ui.rs src/native/tools.rs src/native/actions.rs src/native/provider/request.rs
git commit -m "fix: distinguish attachment failures and bound range reads"
```

### Task 5: Одна модель и один набор уровней от меню до запроса

**Files:**
- Create: `src/native/effort.rs`
- Modify: `src/native.rs:175-262`, `src/native/models.rs:91-218,1190-1300`, `src/native/model_config.rs:127-133,453-573`, `src/native/commands.rs:460-512,1008-1057,1201-1237`, `src/native/ui/models.rs:555-923`, `src/native/agent.rs:298-355,645-653`, `src/native/turn.rs:11-80,156-217`, `src/native/provider/request.rs:192-295`
- Test: `src/native/effort.rs`, `src/native/models.rs:1593-1625`

**Interfaces:**
- Consumes: `ModelSettings::available_reasoning(&self, connection: &Connection) -> Vec<Reasoning>` уже фильтрует. `ProjectModels::resolve` выбирает проект. `choose_reasoning` сейчас смотрит на `selected_index`.
- Produces: `effort::resolve(state: &State, root: &Path, session: &Session) -> Result<Option<Resolved>>`. `Resolved` хранит provider, allowed, source и warning. `Efforts::set(&mut self, id: u32, model: &str, level: Reasoning)` и `freeze(&self, id: u32, model: &str, allowed: &[Reasoning], fallback: Reasoning) -> Result<Reasoning>`.

- [ ] **1.** Добавить проверку в `src/native/effort.rs`.

```rust
#[test]
fn tui12_05_frozen() {
    use Reasoning::{High, Low, ProviderDefault as D};
    let mut e = Efforts::default();
    e.set(7, "m", High);
    let turn = e.freeze(7, "m", &[D, High], D).unwrap();
    e.set(7, "m", Low);
    assert_eq!(turn, High);
    assert_eq!(e.freeze(8, "m", &[D, High], D).unwrap(), D);
    assert!(e.freeze(7, "m", &[D], D).is_err());
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_05_`. До правки нет `Efforts`.
- [ ] **3.** В `effort.rs` использовать порядок модели «чат → одобренный проект → профиль». Для уровня тот же порядок, с проверкой пары подключения и модели. Учитывать проектные ограничения, отображения API и `enabled_reasoning`. Различать отсутствие настройки и пустой список. ProviderDefault разрешён всегда. Явный недоступный ввод отклонять до сети, отключённый сохранённый выбор сбрасывать с пояснением.
- [ ] **4.** В `ui/models.rs` дать одно явное сохранение доступных уровней, в незавершённой форме пометить промежуточный выбор. Сохранить фильтр пары в профиле. Быстрый выбор записывать только в текущую сессию через `#[serde(default)]`, без изменения проекта и модели профиля. При отмене вернуть старое состояние.
- [ ] **5.** Убрать раздельные вычисления из меню, live_reasoning, строки состояния и сборки запроса. Для `--safe` всегда оставлять сохранённую модель профиля без переопределений. Зафиксировать `Resolved` на весь ход, включая повторные вызовы после инструментов. Перед каждым запросом проверить уровень по этому снимку. В следующем ходе разрешить заново.
- [ ] **6.** На локальном приёмнике проверить `None`, `Some([])`, `Some([High])`, одинаковые ID на разных подключениях, переключение в потоке, проектное переопределение, смену API, перезапуск, `off`, `max` и пользовательские сопоставления. Сверить реальные JSON всех трёх протоколов. Для недоступного явного уровня число запросов равно 0.
- [ ] **7.** Повторить `cargo test --locked --bin karrycode tui12_05_`. Все выбранные тесты проходят.
- [ ] **8.** Сохранить проверенное изменение.

```sh
git add -- src/native/effort.rs src/native.rs src/native/models.rs src/native/model_config.rs src/native/commands.rs src/native/ui/models.rs src/native/agent.rs src/native/turn.rs src/native/provider/request.rs
git commit -m "fix: resolve model and reasoning consistently per conversation and turn"
```

### Task 6: Убрать окно Checking isolation и предотвратить поздний запуск

**Files:**
- Create: `src/native/events.rs`
- Modify: `src/native.rs:12-44`, `src/native/actions.rs:781-928`, `src/native/ui.rs:2368-2385,2497-2598`, `src/native/sandbox.rs:108-126`, `src/native/sandbox/windows.rs:235-273`
- Test: `src/native/events.rs`, `src/native/actions.rs`

**Interfaces:**
- Consumes: `actions::command_in_chat`, `Workspace::probe`, `Screen::wait_for_tool`, `AtomicBool`.
- Produces: `OpKey { session: u128, turn: u64, op: u64 }`, `Probe::new(key: OpKey) -> Probe`, `visible(&self, ms: u64) -> bool`, `cancel(&mut self)`, `accept(&mut self, key: OpKey) -> bool`. Принятый результат проверки ещё требует обычного решения о запуске.

- [ ] **1.** Добавить проверку в `src/native/events.rs`.

```rust
#[test]
fn tui12_06_late() {
    let k = OpKey { session: 1, turn: 8, op: 2 };
    let mut p = Probe::new(k);
    assert!(!p.visible(299));
    assert!(p.visible(301));
    p.cancel();
    assert!(!p.visible(500));
    assert!(!p.accept(k));
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_06_`. До правки нет адресованного состояния ожидания.
- [ ] **3.** В `events.rs` сделать одноразовый переход проверки в завершённое состояние. Сравнить все поля ключа. До вкладок использовать уникальный ID текущего сеанса и возрастающие номера хода и операции.
- [ ] **4.** В `wait_for_tool` для проверки рисовать одну строку над полем после 300 мс. По завершении убрать. Оставить набор, вставку, прокрутку, `F6` и возврат в тот же черновик. Удалить вызов центрального `busy` только для этого ожидания.
- [ ] **5.** При Esc немедленно отозвать ключ, установить флаг остановки и игнорировать поздний результат. В `command_in_chat` ещё раз проверить отмену, согласие и ключ непосредственно перед стартом. Отдельно проверить мгновенный успех, долгий отказ и непрерываемую проверку. Счётчик тестовых запусков после отмены равен 0.
- [ ] **6.** Повторить `cargo test --locked --bin karrycode tui12_06_`. Все выбранные тесты проходят.
- [ ] **7.** Сохранить проверенное изменение.

```sh
git add -- src/native/events.rs src/native.rs src/native/actions.rs src/native/ui.rs src/native/sandbox.rs src/native/sandbox/windows.rs
git commit -m "fix: keep isolation probes inline and cancel stale launches"
```

**Проверка этапа.** Собрать рабочий бинарник, повторить исходные три жалобы со стенда задачи 1. Перезапустить с тем же тестовым профилем. Сравнить содержимое черновика и фактический запрос. Ошибку старой версии, которая не повторилась, описать отдельно от подтверждённого исправления.

<a id="stage-3"></a>

## Этап III. Экран и навигация

### Task 7: Одна геометрия для текста, фокуса и мыши

**Files:**
- Create: `src/native/ui/layout.rs`, `src/native/ui/input.rs`
- Modify: `src/native/ui.rs:9-45,649-740,878-1104,1385-1475,2145-2312,3479-3550`, `src/native/ui/selection.rs:29-120`, `src/native/ui/render.rs:221-337`
- Test: `src/native/ui/input.rs`, `src/native/ui/layout.rs`

**Interfaces:**
- Consumes: `Draft`, события Crossterm, `Viewport` и `Selection`.
- Produces: `layout::compute(cols: u16, rows: u16, overview: bool, lines: usize, choices: u16) -> Layout`. Прямоугольники с включённым началом и исключённым концом. `Press::new(epoch: u64, id: u64) -> Press` и `release(self, epoch: u64, id: u64, dragged: bool) -> bool`.

- [ ] **1.** Добавить проверку в `src/native/ui/input.rs`.

```rust
#[test]
fn tui12_07_stale() {
    assert!(!Press::new(1, 7).release(2, 7, false));
    assert!(!Press::new(1, 7).release(1, 8, false));
    assert!(!Press::new(1, 7).release(1, 7, true));
    assert!(Press::new(1, 7).release(1, 7, false));
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_07_`. До правки нет `Press`.
- [ ] **3.** В `layout.rs` вернуть зоны вкладок, истории, редактора, настроек, подсказок, списка и обзора. В `input.rs` создать `route(event: Event, layout: &Layout, focus: &mut Focus) -> Option<UiAction>`. Сопоставлять кнопки с ID действия, включая ключ подтверждаемой операции. Номер геометрии менять при сдвиге зон, смене вкладки или действия.
- [ ] **4.** Обработать отпускание над тем же элементом. Drag выделяет, колесо действует под указателем. Рамки инертны. После Resize сбросить нажатие, обновить кадр до следующего попадания. Приоритет у локальной панели и дополнения, затем у истории и редактора. F8 всегда может остановить активное управление окном.
- [ ] **5.** Перевести чтение клавиш и мыши на общий маршрут. При выходе, ошибке входа и штатной обработке паники восстановить курсор, стили, режим терминала, мышь, bracketed paste и экран. В `-p` не включать их. Проверить копирование ссылок и исходного кода при обратном выделении.
- [ ] **6.** Повторить `cargo test --locked --bin karrycode tui12_07_`. Все выбранные тесты проходят.
- [ ] **7.** Сохранить проверенное изменение.

```sh
git add -- src/native/ui/layout.rs src/native/ui/input.rs src/native/ui.rs src/native/ui/selection.rs src/native/ui/render.rs
git commit -m "refactor: share terminal geometry and action routing"
```

### Task 8: Перенести Ленту и рамку ввода с нейтральной темой

**Files:**
- Modify: `src/native/ui/layout.rs`, `src/native/ui.rs:1444-1963,2163-2312,2915-2920`, `src/native/ui/render.rs:12-142,396-517`, `src/native/ui/theme.rs:9-160`, `src/native/appearance.rs:60-96,174-182`, `src/native/settings.rs:15-45,133-171`
- Test: `src/native/ui/layout.rs`, `src/native/ui/theme.rs`

**Interfaces:**
- Consumes: `layout::compute(cols: u16, rows: u16, overview: bool, lines: usize, choices: u16) -> Layout` и `Draft`.
- Produces: `Layout.editor: Rect`, `Layout.rail: Option<Rect>`, `Layout.caret_row: u16`, `Rect::xywh(self) -> (u16,u16,u16,u16)`. `Theme::Neutral` и `Screen::draw_draft(&mut self, layout: &Layout) -> Result<()>`.

- [ ] **1.** Добавить проверку в `src/native/ui/layout.rs`.

```rust
#[test]
fn tui12_08_frame() {
    let l = compute(120, 30, true, 1, 0);
    assert_eq!(l.editor.xywh(), (1,22,90,7));
    assert_eq!(l.rail.unwrap().xywh(), (91,0,28,29));
    assert_eq!(l.caret_row, 24);
    assert_eq!(compute(120,30,false,1,0).editor.xywh(), (1,22,118,7));
    assert!(compute(99,24,true,1,0).rail.is_none());
    assert!(compute(100,24,true,1,0).rail.is_some());
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_08_`. До правки координаты старой шапки и поля отличаются.
- [ ] **3.** Для 120×30 зафиксировать вкладки y=0, историю 1–21 с полями 2, рамку 22–28, текст 23–25, линию 26, настройки 27, подсказки 29. Последнюю колонку оставить свободной. Рамка растёт вверх до четырёх строк текста, затем внутренняя прокрутка. На 40×14 уменьшать резерв, сохранять каретку, доступ и вопросы.
- [ ] **4.** В `draw_draft` разделить зоны `+`, текста, элемента, крестика и `↵`. Показать «Напиши сообщение…» после тонкой каретки. Клик по тексту ставит курсор по ширине ячеек. Клик по вставке открывает просмотр с прокруткой, крестик или Backspace удаляет её целиком. Оставить букву под ним различимой. Внизу полужирная модель, точка, уровень и компактный режим справа.
- [ ] **5.** В `theme.rs` добавить нейтральную тему по умолчанию для нового профиля, поддержать ограниченную палитру. Записанные темы и явная шапка расширения приоритетны. В `ui.rs` скрыть встроенную шапку до `/header`. Запрос выделить полосой, убрать левый отступ аватара. Панели заканчиваются рамкой сразу после кнопок. Проверить переполнение и хвосты после короткой перерисовки.
- [ ] **6.** Повторить `cargo test --locked --bin karrycode tui12_08_`. Все выбранные тесты проходят.
- [ ] **7.** Сохранить проверенное изменение.

```sh
git add -- src/native/ui/layout.rs src/native/ui.rs src/native/ui/render.rs src/native/ui/theme.rs src/native/appearance.rs src/native/settings.rs
git commit -m "feat: render the approved neutral feed and inline editor"
```

### Task 9: Короткий список команд строго под редактором

**Files:**
- Create: `src/native/ui/picker.rs`
- Modify: `src/native/ui.rs:38-48,878-960,1105-1229,1349-1384,1444-1533`, `src/native/ui/layout.rs`, `src/native/ui/input.rs`, `src/native/catalog.rs`
- Test: `src/native/ui/picker.rs`

**Interfaces:**
- Consumes: `catalog::find(query: &str, scope: Scope) -> Vec<Entry>` и `Layout`.
- Produces: `picker::height(rows: u16, matches: usize) -> u16` и `Picker::advance(&mut self, delta: i32)`. В `Picker` отдельно хранить query, selected и first.

- [ ] **1.** Добавить проверку в `src/native/ui/picker.rs`.

```rust
#[test]
fn tui12_09_height() {
    assert_eq!([14,16,17,19,20,30].map(|h| height(h,35)), [2,2,3,3,4,4]);
    assert_eq!([0,1,2,9].map(|n| height(30,n)), [1,1,2,4]);
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_09_`. До правки не определена высота отдельного списка.
- [ ] **3.** Обновить старый тест `the_menu_filters_commands_by_prefix`, сохранив случаи поиска `/st`, `/co` и дополнения `draft /per`. В `ui.rs` открывать список по `/` в начале строки, `Ctrl+P` и клику «/ Команды». В середине черновика оставить явное дополнение последнего `/`-токена через Tab. Для поиска поверх текста изолировать запрос от `Draft`. Пути со слешем не запускать. Сохранить форму дополнения `@`.
- [ ] **4.** В `picker.rs` смещать рамку вверх ровно на число показанных строк. Позиция и число совпадений в нижней рамке, индикатор прокрутки справа. Нет результатов — одна неактивная строка. Видимые пункты выбирать стрелками, колесом, PgUp/PgDn, Home/End. Enter и клик принимают один раз. Esc и × только закрывают.
- [ ] **5.** Проверить последний пункт списка, сужение фильтра после End, пустой поиск, переключение языка и ввод во время ответа. Сравнить `Draft`, каретку и прокрутку истории до и после. Сохранить быстрый ввод команд с аргументами без подмены текста первым совпадением.
- [ ] **6.** Повторить `cargo test --locked --bin karrycode tui12_09_`. Все выбранные тесты проходят.
- [ ] **7.** Сохранить проверенное изменение.

```sh
git add -- src/native/ui/picker.rs src/native/ui.rs src/native/ui/layout.rs src/native/ui/input.rs src/native/catalog.rs
git commit -m "feat: keep command search in a short list below the composer"
```

### Task 10: Обзор, режим доступа и все вложенные экраны

**Files:**
- Create: `src/native/ui/overview.rs`
- Modify: `src/native/ui.rs:741-814,1995-2163,2313-2496,2621-3478`, `src/native/ui/input.rs`, `src/native/ui/models.rs:269-1044`, `src/native/permissions.rs:83-134`, `src/native/settings.rs:126-325`, `src/native/catalog.rs`, `src/native/commands.rs:23-73,270-293,778-860`, `src/native/onboarding.rs:21-90`, `src/native/appearance.rs:370-430`, `src/native/extensions.rs:806-920`, `src/native/changes.rs:238-282`, `src/native/work_plan.rs:42-76,167-196`
- Test: `src/native/ui/overview.rs`, `src/native/permissions.rs`

**Interfaces:**
- Consumes: `work_plan::WorkPlan`, `changes::Batch`, `Mode::ALL`, `Layout`, `UiAction` и `Resolved`.
- Produces: `overview::visible(wanted: bool, cols: u16) -> bool`, `Batch::line_counts(&self) -> Vec<(PathBuf,usize,usize)>`, `Screen::access_menu(&mut self) -> Result<()>`.

- [ ] **1.** Добавить проверку в `src/native/ui/overview.rs`.

```rust
#[test]
fn tui12_10_access() {
    use crate::native::permissions::Mode;
    assert_eq!(Mode::ALL.map(|m| m.label()), ["Ask","Auto","Full Access"]);
    assert_eq!(Mode::default().identifier(), "auto");
    assert_eq!([99,100,99,120].map(|w| visible(true,w)), [false,true,false,true]);
    assert!(!visible(false,120));
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_10_`. До правки названия режимов локализованы, а `visible` отсутствует.
- [ ] **3.** Показывать план, фактически применённые diff и заполнение контекста. Считать по файлу от первой применённой основы до последней версии с учётом отмены. Не выдавать чужие изменения за собственные. При неизвестной основе показывать путь без чисел. Клик ведёт к задачам, diff или статусу. Заголовок, F4 и `/overview` меняют вид. Под 100 столбцов открывать временную панель, сохраняя исходный выбор.
- [ ] **4.** Развести `access_menu` на три строки и полное `/permissions` с режимом диалога. Сохранить правила из `Mode::description`. По умолчанию фокус подтверждения Full Access на «Назад». Смена режима не одобряет уже ожидающую операцию. Для выбора модели и уровня сделать `Alt+M`, `Alt+L` и клики по статусу.
- [ ] **5.** Там, где доступно действие клавишей, добавить соответствующий клик и наоборот. Перевести общие choose, report, ask_text, review, формы подключений, первый запуск, настройки, MCP, скиллы, расширения и панели на фокус и клики из задачи 7. На малой высоте прокручивать тело, оставлять кнопки и активную строку. В обеих локалях пройти [карту](2026-12-13-karrycode-tui-compatibility.md), включая возврат и отказ. Не менять полномочия пакетов.
- [ ] **6.** Повторить `cargo test --locked --bin karrycode tui12_10_`. Все выбранные тесты проходят.
- [ ] **7.** Сохранить проверенное изменение.

```sh
git add -- src/native/ui/overview.rs src/native/ui.rs src/native/ui/input.rs src/native/ui/models.rs src/native/permissions.rs src/native/settings.rs src/native/catalog.rs src/native/commands.rs src/native/onboarding.rs src/native/appearance.rs src/native/extensions.rs src/native/changes.rs src/native/work_plan.rs
git commit -m "feat: add a collapsible overview and direct access controls"
```

### Task 11: Изображения в сообщении пользователя

**Files:**
- Create: `src/native/media.rs`
- Modify: `Cargo.toml:8-27`, `Cargo.lock:1-5`, `src/native.rs:12-44`, `src/native/draft.rs`, `src/native/ui/selection.rs:336-379`, `src/native/ui.rs:958-978,1276-1293`, `src/native/agent.rs:539-591`, `src/native/turn.rs:11-115`, `src/native/provider/request.rs:68-191,315-381`
- Test: `src/native/media.rs`, `src/native/provider/request.rs`

**Interfaces:**
- Consumes: `draft::prepare`, `Provider.vision`, `Visual` и `Protocol`. Текущий `attach_image` оформляет снимок инструмента.
- Produces: `media::decode(bytes: &[u8]) -> Result<Visual>`, `media::block(protocol: Protocol, image: &Visual) -> Value`. `Prepared` хранит ссылки на изображения только в памяти.

- [ ] **1.** Добавить проверку в `src/native/media.rs`.

```rust
#[test]
fn tui12_11_images() {
    let v = Visual { mime: "image/png".into(), data: "YQ==".into() };
    assert_eq!(block(Protocol::ChatCompletions,&v)["type"], "image_url");
    assert_eq!(block(Protocol::Responses,&v)["type"], "input_image");
    assert_eq!(block(Protocol::AnthropicMessages,&v)["source"]["type"], "base64");
    assert!(decode(b"not a PNG").is_err());
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_11_`. До правки нет декодера пользовательских вложений.
- [ ] **3.** В `Cargo.toml` выбрать совместимую с Rust 1.89 версию `image` с выключенными default-features и только png, jpeg. Проверить формат, реальное декодирование и размеры до отправки. Предлагаемые начальные лимиты на сообщение — 8 МиБ входных байтов, 16 млн пикселей суммарно и не выше известного лимита конкретного провайдера. Не менять лимиты скриншотов инструментов.
- [ ] **4.** В Windows принять PNG или DIB из буфера через Ctrl+V и F7 с проверкой размеров до выделения, при отсутствии картинки оставить старую текстовую вставку. Из проекта разрешить PNG/JPEG с прежней проверкой пути на обеих ОС. При отказе vision сохранить исходный текст и предложить смену модели либо удаление изображения.
- [ ] **5.** В `provider/request.rs` собрать одну последовательность текста и блоков пользователя в исходном порядке. В повторном запросе с историей не дублировать вложение как новое. Хранить в сессии только безопасную подпись, при отсутствии байтов после открытия предложить повторно приложить. На настоящих миниатюрных PNG/JPEG и повреждённом файле проверить три тела запросов и отсутствие base64 в профиле и логах.
- [ ] **6.** Повторить `cargo test --locked --bin karrycode tui12_11_`. Все выбранные тесты проходят.
- [ ] **7.** Сохранить проверенное изменение.

```sh
git add -- src/native/media.rs Cargo.toml Cargo.lock src/native.rs src/native/draft.rs src/native/ui/selection.rs src/native/ui.rs src/native/agent.rs src/native/turn.rs src/native/provider/request.rs
git commit -m "feat: attach validated user images without duplicating tool screenshots"
```

<a id="stage-4"></a>

## Этап IV. Ответ, команда и вопросы

### Task 12: Свернуть подробности ответа в один блок

**Files:**
- Create: `src/native/ui/details.rs`
- Modify: `src/native.rs:243-262`, `src/native/ui.rs:603-645,1065-1075,1154-1162,3661-3854,4077-4094,4242-4260`, `src/native/ui/input.rs`, `src/native/provider/stream.rs:13-35,73-102,200-315`, `src/native/turn.rs:11-110,238-373`, `src/native/actions.rs:20-83`
- Test: `src/native/ui/details.rs`, `src/native/provider/stream.rs`

**Interfaces:**
- Consumes: `OpKey`, `Message`, `Reply` и `Delta`. `Message.summary` уже обозначает сжатие контекста.
- Produces: `Details::default() -> Details`, `started(&mut self, key: OpKey)`, `toggle_group(&mut self, key: OpKey)`, `is_open(&self, key: OpKey) -> bool`, `tool_open(&self, key: OpKey) -> bool`. В `Reply` добавить `public_summary: Option<String>`.

- [ ] **1.** Добавить проверку в `src/native/ui/details.rs`.

```rust
#[test]
fn tui12_12_group() {
    let k = OpKey { session: 8, turn: 1, op: 3 };
    let mut d = Details::default();
    assert!(!d.is_open(k));
    d.started(k);
    d.toggle_group(k);
    d.started(k);
    assert!(!d.is_open(k));
    d.toggle_group(k);
    assert!(d.tool_open(k));
    assert!(!d.is_open(OpKey { session: 9, ..k }));
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_12_`. До правки `Screen` хранит два общих флага.
- [ ] **3.** В `details.rs` разделить состояние ответа по (session, turn), инструмента по полному ключу. Заголовок «Подробности», длительность, число операций и доступный diff. Внутри независимые «Рассуждения» и «Инструменты» с именем, целью и статусом каждого действия. Сохранять состояние при сворачивании и повторном открытии.
- [ ] **4.** Рендерить только явно предназначенное пользователю резюме провайдера. Без него скрыть строку. Не использовать raw_reasoning, старый внутренний текст или сжатие контекста в качестве пояснения. Сохранить обязательные протокольные блоки отдельно. Обновить прежние тесты F2/F3 проверками доступности той же информации по новым клавишам.
- [ ] **5.** Клик по длительности и F2 переключают родителя. F3 и Alt+R открывают нужный раздел напрямую. Tab/Shift+Tab, Enter, Esc доступны с клавиатуры. Сохранять точку чтения по ID сообщения и смещению. Внизу следовать за потоком, выше показывать переход к новым строкам. Ошибки и ожидающие решения всегда снаружи.
- [ ] **6.** Повторить `cargo test --locked --bin karrycode tui12_12_`. Все выбранные тесты проходят.
- [ ] **7.** Сохранить проверенное изменение.

```sh
git add -- src/native/ui/details.rs src/native.rs src/native/ui.rs src/native/ui/input.rs src/native/provider/stream.rs src/native/turn.rs src/native/actions.rs
git commit -m "feat: group per-response tool details and public summaries"
```

### Task 13: Показывать запускаемую команду и живые stdout и stderr

**Files:**
- Create: `src/native/output.rs`
- Modify: `src/native.rs:12-44`, `src/native/tasks.rs:257-418,450-589`, `src/native/sandbox.rs:32-49,215-262`, `src/native/sandbox/windows.rs:414-570`, `src/native/events.rs`, `src/native/actions.rs:829-927`, `src/native/ui.rs:2497-2598`, `src/native/ui/details.rs`, `src/native/project_tools.rs:68-122`
- Test: `src/native/output.rs`, `src/native/tasks.rs`

**Interfaces:**
- Consumes: `OpKey`, `Details::started(&mut self, key: OpKey)` и уже проверенный запуск `command_in_chat`.
- Produces: `Scrubber::new(secrets: &[&str]) -> Scrubber`, `push(&mut self, bytes: &[u8]) -> String`, `finish(&mut self) -> String`. `CommandEvent::{Started(String),Out(String),Err(String),Done{code:Option<i32>,ms:u64,cancelled:bool}}` передавать вместе с ключом.

- [ ] **1.** Добавить проверку в `src/native/output.rs`.

```rust
#[test]
fn tui12_13_split() {
    let mut s = Scrubber::new(&["fixture-secret"]);
    let mut shown = s.push(b"\xd1");
    shown += &s.push(b"\x8f\x1b[3");
    shown += &s.push(b"1m fixture-se");
    shown += &s.push(b"cret\n");
    shown += &s.finish();
    assert!(shown.contains('я') && !shown.contains('\u{fffd}'));
    assert!(!shown.contains("fixture-") && !shown.contains('\x1b'));
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_13_`. До правки нет безопасной обработки фрагментов.
- [ ] **3.** В `output.rs` обрабатывать каждый поток отдельно. Сохранять незавершённые UTF-8/UTF-16, CSI, OSC и возможное начало секрета между чтениями. Очищать и маскировать также команду, аргументы, сообщения об ошибке и итог до вывода и записи. Сохранить обработку PowerShell и CLIXML. Не менять машинный stdout рабочего процесса расширений.
- [ ] **4.** В `tasks.rs` и Windows-изоляции читать оба временных потока по мере роста с независимых позиций без сдвига указателя записи дочернего процесса. Использовать отдельные безопасные дескрипторы для чтения. Сохранить лимит 16 МиБ, тайм-аут, остановку дерева, дочитать остаток перед Done. Передавать ограниченные пачки, держать страницы очищенного вывода до удаления из кэша с явной пометкой при усечении.
- [ ] **5.** После разрешения и фактического старта дать `Started` с полной командой после маскирования, показать `$` и перенос по ячейкам. Автораскрытие один раз на новый ключ. Клик по команде скрывает только её вывод. Отмена сохраняет полученное. У завершения показать длительность, код или причину отсутствия кода. Ошибка видна и при свернутой группе.
- [ ] **6.** Проверить дочерним процессом с барьером «первая строка → ожидание разрешения теста → stderr → код 7». Тест освобождает барьер только после первого кадра. Повторить без вывода, с отменой и в изоляции на обеих ОС. При отказе нет Started и процесса.
- [ ] **7.** Повторить `cargo test --locked --bin karrycode tui12_13_`. Все выбранные тесты проходят.
- [ ] **8.** Сохранить проверенное изменение.

```sh
git add -- src/native/output.rs src/native.rs src/native/tasks.rs src/native/sandbox.rs src/native/sandbox/windows.rs src/native/events.rs src/native/actions.rs src/native/ui.rs src/native/ui/details.rs src/native/project_tools.rs
git commit -m "feat: stream sanitized command output with exit status and cancellation"
```

### Task 14: Одиночные и групповые вопросы с правкой итога

**Files:**
- Create: `src/native/questions.rs`
- Modify: `src/native.rs:12-44`, `src/native/tools.rs:74-160,295-307,429-478`, `src/native/actions.rs:285-333`, `src/native/ui.rs:2163-2312,2391-2497`, `src/native/ui/input.rs`, `src/native/ui/layout.rs`, `src/native/headless.rs:28-78`
- Test: `src/native/questions.rs`, `src/native/tools.rs`

**Interfaces:**
- Consumes: `tools::decode(name: &str, arguments: &str) -> Option<Value>`, `OpKey`, `Draft` и формат `ask_user` с text/options.
- Produces: `Questions::parse(action: &Value) -> Result<Questions>`, `answer(&mut self, index: usize, text: &str)`, `confirm(&self) -> Result<Value>` и `cancel(&self) -> Value` для группы. Индексы от нуля, нумерация на экране с единицы.

- [ ] **1.** Добавить проверку в `src/native/questions.rs`.

```rust
#[test]
fn tui12_14_summary() -> anyhow::Result<()> {
    let mut q = Questions::parse(&json!({"questions":[
        {"title":"ОС","text":"Где?","options":[]},
        {"title":"Тесты","text":"Какие?","options":[]}
    ]}))?;
    q.answer(1, "все");
    assert!(q.confirm().is_err());
    q.answer(0, "Win");
    q.answer(0, "Linux");
    assert_eq!(q.confirm()?, json!({"answers":[
        {"index":0,"answer":"Linux"},{"index":1,"answer":"все"}
    ]}));
    assert_eq!(q.cancel(), json!({"cancelled":true}));
    Ok(())
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_14_`. До правки нет состояния группы.
- [ ] **3.** Расширить схему в `tools.rs` полем questions. Элемент содержит title, text, options с label, description и recommended. Старый одиночный вопрос возвращает строку без отдельного итога. Для нескольких собрать один JSON после подтверждения. Не смешивать два формата, не выдавать пустой ответ за выбор. В `-p` инструмент не предлагать.
- [ ] **4.** Вместо редактора отрисовать счётчик, вкладки с разделителями, «Итог», варианты и «Свой ответ». Цифра, Enter и клик принимают выбор и ведут к следующему пропуску. Tab/Shift+Tab сохраняют введённый текст. В итоге строка ведёт к правке только своего ответа. Блокировать неполную отправку.
- [ ] **5.** Esc сворачивает до счётчика, F9 и клик возвращают. Отмена отдельна. Пока ожидается ответ, новый ввод хранить без отправки. Проверить 40×14, длинный заголовок, смену вкладки и ноль отправленных ответов до подтверждения.
- [ ] **6.** Повторить `cargo test --locked --bin karrycode tui12_14_`. Все выбранные тесты проходят.
- [ ] **7.** Сохранить проверенное изменение.

```sh
git add -- src/native/questions.rs src/native.rs src/native/tools.rs src/native/actions.rs src/native/ui.rs src/native/ui/input.rs src/native/ui/layout.rs src/native/headless.rs
git commit -m "feat: support editable grouped questions and keep legacy replies"
```

**Проверка этапа.** Пройти экраны [команд](../specs/karrycode-terminal/commands.png), [вопросов](../specs/karrycode-terminal/questions.png), [итога](../specs/karrycode-terminal/summary.png), [режимов](../specs/karrycode-terminal/access.png) и [результата команды](../specs/karrycode-terminal/output.png). Сравнивать ячейки, границы и попадания мыши. Числа прогонов демонстрации не засчитывать рабочему коду.

<a id="stage-5"></a>

## Этап V. Независимые сессии и защита изменений

### Task 15: Стабильные сессии и вкладки без потери черновика

**Files:**
- Create: `src/native/tabs.rs`
- Modify: `src/native.rs:12-44,233-305`, `src/native/agent.rs:5-49,64-145,298-376,591-631`, `src/native/ui.rs:603-740,815-839,1444-1533`, `src/native/ui/input.rs`, `src/native/commands.rs:175-263,590-736,1178-1189`, `src/native/compact.rs:365-417`
- Test: `src/native/tabs.rs`, `src/native.rs`

**Interfaces:**
- Consumes: `Session`, `Draft`, `Details`, `OpKey` и атомарный `save(work: &Path, state: &State) -> Result<()>`.
- Produces: `tabs::assign_ids(sessions: &mut [Session]) -> Result<()>`. `Session.id: Option<String>` из 32 шестнадцатеричных цифр. `Tabs::open(&mut self, session: u128)`, `close_idle(&mut self, session: u128) -> bool`, `restore(&mut self) -> Option<u128>`.

- [ ] **1.** Добавить проверку в `src/native/tabs.rs`.

```rust
#[test]
fn tui12_15_migrate() -> anyhow::Result<()> {
    let mut s = vec![Session::default(), Session::default()];
    assign_ids(&mut s)?;
    let id = s[0].id.clone().unwrap();
    assert_eq!(id.len(),32);
    assert_ne!(s[0].id,s[1].id);
    s.swap(0,1);
    assign_ids(&mut s)?;
    assert_eq!(s[1].id.as_deref(),Some(id.as_str()));
    Ok(())
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_15_`. До правки у `Session` нет ID.
- [ ] **3.** В `tabs.rs` назначать уникальные ID через getrandom при загрузке, устранять дубли. Сохранять при штатной записи, не переписывать профиль при одном чтении. Старые JSON должны читаться, предел снимка 32 МиБ сохраняется. Временные сессии, вложения, закрытые черновики и выданные права не сериализовать.
- [ ] **4.** Вынести состояние одной беседы из `Agent` и `Screen` в `TabState`. Хранить историю, каталог, план, выбор модели, режим, черновик с кареткой, историю ввода, панель, вопросы, прокрутку, подробности, очередь, undo, результаты, провайдерские данные и ссылки на ресурсы сеанса. Единственный терминал и профиль остаются снаружи.
- [ ] **5.** Вкладка называется по первой обычной строке без содержимого вложений или «Новая сессия». `/sessions` активирует имеющийся ID. Верхний + и Alt+N создают. × и Alt+W закрывают без удаления. ↶ и Alt+T возвращают. Последнее закрытие оставляет чистый ввод. Активную работу закрывать только через выбор «Остановить / Вернуться».
- [ ] **6.** Проверить десять вкладок с разными черновиками. Alt+←/→, Alt+1…9, доступные Ctrl+Tab и Ctrl+Shift+Tab, колесо и стрелки строки вкладок. Плюс и активная вкладка видны. Ctrl+W удаляет слово. Смена ширины и `/compact` не путают ID. На этом шаге параллельный запуск ещё закрыт.
- [ ] **7.** Повторить `cargo test --locked --bin karrycode tui12_15_`. Все выбранные тесты проходят.
- [ ] **8.** Сохранить проверенное изменение.

```sh
git add -- src/native/tabs.rs src/native.rs src/native/agent.rs src/native/ui.rs src/native/ui/input.rs src/native/commands.rs src/native/compact.rs
git commit -m "feat: isolate conversation state behind persistent session tabs"
```

### Task 16: Освободить терминал во время запросов и подтверждений

**Files:**
- Create: `src/native/runtime.rs`
- Modify: `src/native.rs:12-44`, `src/native/events.rs`, `src/native/tabs.rs`, `src/native/agent.rs:5-49,298-538,591-631`, `src/native/turn.rs:11-391`, `src/native/actions.rs:20-85,750-781,829-955`, `src/native/ui.rs:878-924,1105-1229,2313-2390,2497-2598,2924-3000`, `src/native/provider/http.rs:82-154`, `src/native/commands.rs:12-75,362-389,860-949`
- Test: `src/native/runtime.rs`, `src/native/events.rs`

**Interfaces:**
- Consumes: `OpKey`, `Resolved`, `TabState`, `RequestPlan`, `Delta`, `CommandEvent` и `Questions`.
- Produces: `Runtime::default() -> Runtime`, `start(&mut self, key: OpKey)`, `retire(&mut self, key: OpKey)`, `accepts(&self, key: OpKey) -> bool` и `dispatch(&mut self, event: Envelope)`. `Envelope { key: OpKey, payload: Payload }`.

- [ ] **1.** Добавить проверку в `src/native/runtime.rs`.

```rust
#[test]
fn tui12_16_late_event() {
    let mut r = Runtime::default();
    let a = OpKey { session: 11, turn: 1, op: 4 };
    r.start(a);
    assert!(!r.accepts(OpKey { session: 12, ..a }));
    r.retire(a);
    r.start(OpKey { turn: 2, ..a });
    assert!(!r.accepts(a));
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_16_`. До правки нет маршрутизации по активной операции.
- [ ] **3.** В `runtime.rs` вынести цикл с состояниями «запрос», «инструмент», «ждёт решения», «завершено», «отменено». Передавать задачам собственные данные и токен отмены. `Agent<'a>` с заимствованным профилем, терминал и объекты Rhai не переносить в поток. Ресурсы, несовместимые с Send, создавать и использовать у одного владельца.
- [ ] **4.** В `turn.rs` и `actions.rs` продолжать ход по ответному событию. Убрать блокирующие ожидания из интерактивного пути, включая review, ask_user, проверку, поиск, подключение и меню. Сохранять продолжение в конкретной вкладке. Фоновые уведомления не перехватывают фокус. Закрытые ключи, повторные решения и старые кадры игнорируются. Headless сохранить отдельным.
- [ ] **5.** Делить обработку событий на ограниченные пачки, между ними читать ввод. Потери текста при переполнении не допускать. Объединять перерисовки, ограничить кэш областью экрана. Проверить синтетический поток, чередование двух источников, повтор разрешения после отмены и ошибку связи. Не повторять инструменты при `/continue`.
- [ ] **6.** Повторить `cargo test --locked --bin karrycode tui12_16_`. Все выбранные тесты проходят.
- [ ] **7.** Сохранить проверенное изменение.

```sh
git add -- src/native/runtime.rs src/native.rs src/native/events.rs src/native/tabs.rs src/native/agent.rs src/native/turn.rs src/native/actions.rs src/native/ui.rs src/native/provider/http.rs src/native/commands.rs
git commit -m "refactor: resume interactive turns from scoped UI events"
```

### Task 17: Остановить устаревший пакет до первой записи

**Files:**
- Create: `src/native/writes.rs`
- Modify: `src/native.rs:12-44`, `src/native/changes.rs:15-120,238-386`, `src/native/files.rs:137-200`, `src/native/project_tools.rs:23-68`, `src/native/sandbox.rs:24-48,127-214`, `src/native/actions.rs:20-150,928-955`, `src/native/extensions.rs:469-580,674-805`, `src/native/commands.rs:335-357,513-538`, `src/native/tabs.rs`, `src/native/runtime.rs`
- Test: `src/native/writes.rs`, `src/native/changes.rs`

**Interfaces:**
- Consumes: `Batch::prepare(root: &Path, changes: Vec<Change>) -> Result<Batch>`, `Batch::apply(self) -> Result<Batch>` и `Workspace::changes`.
- Produces: `Baseline::default() -> Baseline`, `remember(&mut self, root: &Path, rel: &Path) -> Result<()>`, `Writes::default() -> Writes` и `apply(&self, base: &Baseline, batch: &Batch) -> Result<Batch>`. Успех возвращает обратный пакет. Ошибка `Conflict` содержит путь, основу, текущее и предлагаемое состояние.

- [ ] **1.** Добавить проверку в `src/native/writes.rs`.

```rust
#[test]
fn tui12_17_alias() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let r = dir.path();
    std::fs::write(r.join("b"), "one")?;
    std::fs::hard_link(r.join("b"), r.join("alias"))?;
    let mut base = Baseline::default();
    for p in ["a","b"] { base.remember(r, Path::new(p))?; }
    std::fs::write(r.join("alias"), "two")?;
    let batch = Batch::prepare(r, vec![
        Change::Create { path:"a".into(), content:"new".into() },
        Change::Delete { path:"b".into() }
    ])?;
    assert!(Writes::default().apply(&base,&batch).is_err());
    assert!(!r.join("a").exists());
    assert_eq!(std::fs::read_to_string(r.join("b"))?, "two");
    Ok(())
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_17_`. До правки до подготовки пакета новая версия b принимается за исходную.
- [ ] **3.** В `writes.rs` сохранить версию при фактическом чтении данных, а при отсутствии чтения при подготовке предложения. Включить отсутствие пути, идентичность объекта и хеш полученных байтов. Для диапазона привязать версию целого файла потоковым хешированием либо потребовать повторное согласованное чтение перед предложением. Не подменять основу повторным чтением в момент подтверждения.
- [ ] **4.** Закреплять два ключа, для расположения и для существующего объекта. Проверять реальные родительские директории, компоненты, регистр файловой системы и идентичность файла на Windows и Unix. Запрещённые ссылки по-прежнему отклонять. Для перемещения и копии учитывать обе стороны. Захватывать отсортированный уникальный набор у одного координатора, повторно разрешать пути под защитой.
- [ ] **5.** В `changes.rs` дать координатору доступ к проверке набора и обратному пакету без потери оригинала при ошибке. Проверить все файлы до первой записи, ещё раз каждый непосредственно перед заменой. При ошибке откатывать только собственный результат, не затирая неожиданную новую версию. Сообщать о неполном откате. Не держать блокировки до ответа пользователя.
- [ ] **6.** Направить через `Writes::apply` все встроенные правки, инициализацию, patch, move, создание, удаление, результаты изоляции, предложения расширений и undo. Для undo брать состояние после своей записи. Сохранить обратный пакет при отказе или конфликте. Проверить создание в ранее пустом месте, замену источника и назначения move, отказ во втором файле, правку после undo-preview и одновременные непересекающиеся пакеты.
- [ ] **7.** Повторить `cargo test --locked --bin karrycode tui12_17_`. Все выбранные тесты проходят.
- [ ] **8.** Сохранить проверенное изменение.

```sh
git add -- src/native/writes.rs src/native.rs src/native/changes.rs src/native/files.rs src/native/project_tools.rs src/native/sandbox.rs src/native/actions.rs src/native/extensions.rs src/native/commands.rs src/native/tabs.rs src/native/runtime.rs
git commit -m "fix: validate read versions before coordinated project writes"
```

### Task 18: Конфликты, прямые процессы и смена каталога

**Files:**
- Modify: `src/native/writes.rs`, `src/native/runtime.rs`, `src/native/tabs.rs`, `src/native/actions.rs:781-955`, `src/native/tasks.rs:450-589`, `src/native/sandbox.rs:32-49,108-150`, `src/native/commands.rs:175-263,335-357`, `src/native/ui.rs:2924-3000`, `src/native/ui/input.rs`
- Test: `src/native/writes.rs`, `src/native/runtime.rs`

**Interfaces:**
- Consumes: `Writes::apply(&self, base: &Baseline, batch: &Batch) -> Result<Batch>` и `Conflict`.
- Produces: `Scope::{Tree(PathBuf),Global}` в `writes`. `Writes::try_exclusive(&self, scope: Scope) -> Result<Option<Lease>>`. Освобождение через Drop. Тип области поиска `catalog::Scope` остаётся отдельным.

- [ ] **1.** Добавить проверку в `src/native/writes.rs`.

```rust
#[test]
fn tui12_18_tree() -> anyhow::Result<()> {
    let d = tempfile::tempdir()?;
    for p in ["app/src","app2"] { std::fs::create_dir_all(d.path().join(p))?; }
    let w = Writes::default();
    let tree = |p: &str| Scope::Tree(d.path().join(p));
    let hold = w.try_exclusive(tree("app"))?.unwrap();
    assert!(w.try_exclusive(tree("app/src"))?.is_none());
    assert!(w.try_exclusive(tree("app2"))?.is_some());
    assert!(w.try_exclusive(Scope::Global)?.is_none());
    drop(hold);
    assert!(w.try_exclusive(Scope::Global)?.is_some());
    Ok(())
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_18_`. До правки нет блокировки пересекающихся областей записи.
- [ ] **3.** В `writes.rs` сопоставлять Tree и Global с активными пакетами и другими процессами. Ожидание ставить в очередь без блокировки UI. Для дерева требовать технически гарантированную область записи. Одного cwd недостаточно. При неопределённости использовать Global. Изолированная временная копия входит в координатор только при переносе изменений.
- [ ] **4.** До прямого запуска показать границы и последствия. Отдельно получить согласие на выход из изоляции. После ожидания повторно проверить ID, каталог и отмену. При остановке дождаться завершения дерева процесса до освобождения Lease. Проверить взаимное исключение в обе стороны, вложенные и соседние каталоги, псевдонимы, прерывание и сбой запуска. Чтение и ответы продолжаются.
- [ ] **5.** В конфликте сохранить предложение и вывести «Сравнить», «Обновить правку», «Отменить». Сравнивать три версии, без молчаливой перезаписи даже в Full Access. Обновление готовит новое предложение, заново проходит согласие и сверку. Повторный конфликт снова останавливает пакет. Другим вкладкам сообщать об устаревших предложениях.
- [ ] **6.** Для `/cd` во время работы предложить остановку, ожидание или новую вкладку. Уже начатый ход остаётся на прежнем каталоге. При смене папки обновить контекст, перепроверить план и доступ, вернуть очередь в черновики. Координатор действует в одном экземпляре KarryCode. Внешние редакторы и другие процессы не подчиняются его блокировкам.
- [ ] **7.** Повторить `cargo test --locked --bin karrycode tui12_18_`. Все выбранные тесты проходят.
- [ ] **8.** Сохранить проверенное изменение.

```sh
git add -- src/native/writes.rs src/native/runtime.rs src/native/tabs.rs src/native/actions.rs src/native/tasks.rs src/native/sandbox.rs src/native/commands.rs src/native/ui.rs src/native/ui/input.rs
git commit -m "feat: review conflicting versions and coordinate direct process writes"
```

### Task 19: Включить параллельные вкладки и отзыв очереди

**Files:**
- Modify: `src/native/runtime.rs`, `src/native/tabs.rs`, `src/native/events.rs`, `src/native/writes.rs`, `src/native/agent.rs:298-538,591-631`, `src/native/turn.rs:11-391`, `src/native/actions.rs:20-85,750-781`, `src/native/subagents.rs:117-191,232-305`, `src/native/settings.rs:46-125`, `src/native/desktop.rs:54-112`, `src/native/ui.rs:878-1229`, `src/native/commands.rs:590-736,843-888`
- Test: `src/native/runtime.rs`, `src/native/tabs.rs`, `src/native/subagents.rs`

**Interfaces:**
- Consumes: `Runtime::dispatch(&mut self, event: Envelope)`, `settings::Settings::delegate_limit(&self, connection: u32) -> u8` и `subagents::Batch::new(count: u8) -> Batch`.
- Produces: `Runtime::try_begin(&mut self, key: OpKey) -> bool`, `queue(&mut self, session: u128, draft: Draft) -> Result<()>` и `retract(&mut self, session: u128) -> Option<Draft>`. `Pool::for_connection(&self, id: u32, limit: u8) -> Arc<subagents::Batch>`.

- [ ] **1.** Добавить проверку в `src/native/runtime.rs`.

```rust
#[test]
fn tui12_19_parallel() -> anyhow::Result<()> {
    let mut r = Runtime::default();
    let a = OpKey { session: 8, turn: 1, op: 1 };
    assert!(r.try_begin(a));
    assert!(r.try_begin(OpKey { session: 9, ..a }));
    assert!(!r.try_begin(OpKey { turn: 2, ..a }));
    let mut d = Draft::default();
    d.insert("ещё");
    r.queue(8,d)?;
    assert!(r.retract(9).is_none());
    assert_eq!(r.retract(8).unwrap().plain(),"ещё");
    Ok(())
}
```

- [ ] **2.** Запустить `cargo test --locked --bin karrycode tui12_19_`. До правки ходы ещё нельзя запускать независимо.
- [ ] **3.** Использовать лимит по ID подключения для вкладок и субагентов. Захватывать слот только вокруг фактического запроса, отпускать до разрешения, вопросов и ожидания записи. Не занимать слот родителем на время работы дочерних запросов. Проверить лимиты 1 и 2, отмену ожидающего запроса и реакцию на известное ограничение провайдера.
- [ ] **4.** Запускать один активный ход на сессию. При занятой вкладке Enter открывает явный выбор постановки следующего сообщения. Клик по очереди возвращает его. Текст без согласия не запускается. После успеха запускать только поставленное в очередь сообщение. После ошибки, отмены и `/cd` вернуть его отдельно от более свежего черновика.
- [ ] **5.** Показывать на вкладке «работает», «нужен ответ», «конфликт», «готово» без захвата фокуса. Проверить, что при зависшем подтверждении в A можно закончить B. При закрытии, смене проекта и выходе отменять адресно. У рабочего стола один владелец, у новой вкладки нет чужих разрешений. Не переносить историю браузера, MCP, снимки, настройки модели и undo.
- [ ] **6.** Синхронизировать два реальных тестовых хода барьерами на чтении и применении. На разных файлах принять оба. На одном принять ровно один, второй сохранить для сравнения. Повторить с группой файлов, отменой, обновлением основы и конфликтом после повторного подтверждения. Проверить целостность снимка после перезапуска.
- [ ] **7.** Повторить `cargo test --locked --bin karrycode tui12_19_`. Все выбранные тесты проходят.
- [ ] **8.** Сохранить проверенное изменение.

```sh
git add -- src/native/runtime.rs src/native/tabs.rs src/native/events.rs src/native/writes.rs src/native/agent.rs src/native/turn.rs src/native/actions.rs src/native/subagents.rs src/native/settings.rs src/native/desktop.rs src/native/ui.rs src/native/commands.rs
git commit -m "feat: run session turns concurrently with scoped approvals and queues"
```

<a id="stage-6"></a>

## Этап VI. Проверка рабочего терминала

### Task 20: Реальный ввод, сравнение и условия выпуска

**Files:**
- Create: `benchmarks/tui_scenarios.py`, `benchmarks/tui.md`
- Modify: `benchmarks/windows_cli.py:147-207,231-300,358-413`, `.github/workflows/ci.yml:20-81`, `README.md:53-132`, `docs/README.ru.md:53-119`
- Test: `benchmarks/tui_scenarios.py`, `tests/extension_worker.rs`, `tests/install.ps1`, `src/native/headless.rs:141-326`, `src/native/agent.rs:849-866`

**Interfaces:**
- Consumes: `windows_cli.Fixture`, `Terminal(command, cwd, env)`, `prepare(name, directory, endpoint, project)` и `seed_karrycode(exe, workspace, env, endpoint)`. Вход — путь к собранному исполняемому файлу.
- Produces: `run_case(exe: Path, size: tuple[int, int], case: str) -> dict` и `check(result: dict) -> None`. В артефакте хранить версию, размер, язык, сценарий, числа действий, длительности и обезличенный итог.

- [ ] **1.** В `benchmarks/tui_scenarios.py` собрать минимальную команду для запуска `picker` на существующем `windows_cli.Terminal` с размером 120×30 вместо исходных 120×34 и записать проверку. Для `picker` набрать «проверка» и переместить каретку в начало, открыть список, прокрутить до конца, закрыть, вставить «я» и считать текст с экрана.

```python
def check(result: dict) -> None:
    rows = result["rows"]
    n = 4 if rows >= 20 else 3 if rows >= 17 else 2
    assert result["modal_errors"] == []
    assert result["sent_requests"] == 0
    assert result["visible_items"] == [n, n]
    assert result["draft_after"] == "япроверка"
    assert result["history_shift"] == 0
```

- [ ] **2.** Запустить `python benchmarks/tui_scenarios.py --exe target/tui-before.exe --case picker --size 120x30`. На исходной версии сценарий должен показать отсутствие нового пути через Ctrl+P. Ошибка установки pywinpty, pyte или psutil не считается результатом проверки интерфейса.
- [ ] **3.** Перепроверить `picker` на новой сборке с проверкой фокуса. Параметризовать размеры PTY и pyte одним размером. В `run_case` использовать новый временный профиль, локальный сервер, предсказуемые входные события, тайм-аут и гарантированное закрытие тестовых детей. Для Linux подключать `pty` и изменение размера через `TIOCSWINSZ` отдельно от Windows-импортов. Для ключницы использовать временную тестовую сессию. Старые регулярные выражения готовности перепроверить по фактическим экранам.
- [ ] **4.** Добавить набор `--case all`. Размеры 40×14, 80×24, 99×24, 100×24, 118×30, 120×30, 140×36. В каждой локали проверить обычный ввод и поток, смену размера при удержании мыши, повторное открытие, пустую и длинную историю, все входы из карты и отсутствие остатка предыдущего кадра. Параметризовать `check` для `picker` по размеру. При высоте 14–16 ждать 2 пункта, 17–19 — 3, при 20 и выше — 4. Сравнить воспроизводимую последовательность из 2200 событий с инвариантами границ, фокуса и доступности выхода.
- [ ] **5.** Добавить случаи ошибки сети до ответа и после инструмента, 401, 429, неподдерживаемой модели, заполнения контекста и отказа записи профиля. Ожидать краткую причину, «Повторить» только для безопасного этапа, изменение модели или подключений по месту. Не повторять уже применённую правку, не уничтожать неотправленный ввод и предыдущий читаемый профиль. При ошибке сверить `--safe`, `--safe-ui`, `-p -`, старую сессию, ручное сжатие, временный чат и отсутствие лишнего stdout.
- [ ] **6.** Выполнить локально следующие проверки. Успех требует код 0 у каждой команды и ненулевое число тестов с префиксом tui12. На Linux заменить путь exe на `target/release/karrycode`.

```powershell
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --bin karrycode tui12_
cargo test --locked
cargo build --locked --release
& .\target\release\karrycode.exe --version
& .\target\release\karrycode.exe --help
$env:PYTHONIOENCODING = 'utf-8'
python benchmarks/tui_scenarios.py --exe target/release/karrycode.exe --case all --out target/tui-after.json
python benchmarks/windows_cli.py --karrycode target/tui-before.exe --runs 5 --out target/tui-before-bench.json
python benchmarks/windows_cli.py --karrycode target/release/karrycode.exe --runs 5 --out target/tui-after-bench.json
```

- [ ] **7.** Вручную сверить подсказки, мигание, кириллицу, выделение, клики и колесо в Windows Terminal, Ubuntu и Arch. На Windows проверить вставку реального тестового изображения. Повторить восемь маршрутов из начала плана на установленных CLI в изолированных профилях. Для терминалов, перехватывающих сочетания, указать работающую альтернативу мышью и клавишами. Не засчитывать принудительный пропуск как успех.
- [ ] **8.** Измерить медиану времени до доступного ввода, память покоя, пик дерева процессов и CPU при одном и том же ответе из 100 строк. Для задержки клавиш поставить отдельные отметки времени от записи события до появления символа в разобранном кадре на 100 вводах в потоке. Существующий опрос памяти раз в 100 мс для этой оценки слишком редок.
- [ ] **9.** Заполнить `benchmarks/tui.md` фактическими числами для старой и новой сборки и матрицей сравнения трёх CLI. Предлагаемые пороги — p95 ввода до 50 мс, ухудшение медианы запуска и пика памяти одной вкладки не более 10% к чистой сборке из того же коммита до правок. При превышении повторить пять раз и исследовать устойчивый регресс. Для десяти вкладок проверить освобождение ресурсов после закрытия, отсутствие роста числа процессов, дескрипторов и подписок за 20 циклов.
- [ ] **10.** В CI добавить детерминированные локальные сценарии без внешних ключей. Сохранить проверки под `x86_64-pc-windows-msvc`, `x86_64-unknown-linux-musl`, установщика Windows, запуска пакета на Arch и `sh -n install.sh`. Замеры времени и сравнение сторонних CLI оставить на контролируемой машине. Обновить обе инструкции запуска, справку, новые клавиши, старые имена и ограничения работы нескольких процессов.
- [ ] **11.** После проверки сохранить результат.

```sh
git add -- benchmarks/tui_scenarios.py benchmarks/tui.md benchmarks/windows_cli.py .github/workflows/ci.yml README.md docs/README.ru.md
git commit -m "test: exercise terminal workflows and document measured compatibility"
```

### Когда считать работу готовой

Должны пройти все применимые строки карты, три исходных сценария и регрессионные тесты. Потеря черновика, чужое согласие, тихая перезапись, утечка секрета, сломанная миграция, застрявший терминал и невосстанавливаемый профиль останавливают выпуск. Проверку возможности отката выполнять на копии тестового профиля. Сохранить снимок до миграции, запустить прежний бинарник на отдельной копии и сверить сохранённые диалоги. Никогда не подменять рабочий профиль пользователя тестовым. Не обещать совместимость обратной записи новых полей старой версией без такой пробы.

На выходе показать рабочую сборку по точному пути, результат проверок и кадры «Обзор», «Лента», «Команды», «Подробности», «Вопросы», «Конфликт» с реальными тестовыми событиями. Отдельно указать непройденные платформы и причины. Публикация, установка и изменение системного профиля остаются отдельным решением.

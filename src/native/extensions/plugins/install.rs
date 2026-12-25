use super::*;
use crate::{native, platform, profile::Profile};
use sha2::{Digest, Sha256};
use std::io::IsTerminal;

pub(super) fn snapshot(dir: &Path, target: Option<&Path>) -> Result<String> {
    checked_folder(dir)?;
    if let Some(target) = target
        && target.exists()
    {
        ensure!(
            !target.canonicalize()?.starts_with(dir.canonicalize()?),
            "Plugin source contains the installation directory"
        );
    }
    let mut paths = BTreeMap::new();
    let mut bytes = 0;
    let mut stack = vec![dir.to_owned()];
    let mut entries = 0;
    while let Some(folder) = stack.pop() {
        for file in fs::read_dir(folder)? {
            let file = file?;
            let path = file.path();
            let name = file.file_name();
            let name = name.to_str().context("Expected UTF-8 filenames")?;
            if matches!(name, ".git" | ".npmrc" | ".env" | ".karrycode" | ".bin")
                || name.starts_with(".env.")
            {
                continue;
            }
            entries += 1;
            let meta = fs::symlink_metadata(&path)?;
            ensure!(
                !crate::safe_files::is_link(&meta) && entries <= 20000,
                "Links or too many plugin files"
            );
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            bytes += meta.len();
            ensure!(
                meta.is_file() && bytes <= 128 * 1024 * 1024,
                "Plugin exceeds 128 MiB"
            );
            let rel = path.strip_prefix(dir)?.to_owned();
            let data = fs::read(&path)?;
            paths.insert(rel.clone(), format!("{:x}", Sha256::digest(&data)));
            if let Some(target) = target {
                let to = target.join(&rel);
                fs::create_dir_all(to.parent().unwrap())?;
                fs::write(to, data)?;
            }
        }
    }
    Ok(model_config::hash(&serde_json::to_vec(&paths)?))
}

fn npm(folder: &Path, package: Option<&str>) -> Result<()> {
    // No command shell or lifecycle scripts. Do not inherit provider tokens or project npm config.
    #[cfg(windows)]
    let mut cmd = {
        let bin = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|p| p.is_absolute())
            .map(|p| p.join("node_modules/npm/bin/npm-cli.js"))
            .find(|p| p.is_file())
            .context("npm CLI missing")?;
        let mut c = Command::new("node");
        c.arg(bin);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = Command::new("npm");
    cmd.env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd.current_dir(folder).args([
        "install",
        "--ignore-scripts",
        "--no-bin-links",
        "--no-audit",
        "--no-fund",
        "--omit=dev",
        "--save-exact",
    ]);
    if let Some(package) = package {
        cmd.arg("--").arg(package);
    }
    let result = cmd.output()?;
    ensure!(
        result.status.success(),
        "npm install failed (scripts disabled)"
    );
    Ok(())
}
fn pinned(source: &str) -> Result<&str> {
    let (name, version) = source.rsplit_once('@').context("Use package@x.y.z")?;
    ensure!(
        regex::Regex::new(r"^(?:@[a-z0-9_-][a-z0-9_.-]*/)?[a-z0-9_][a-z0-9_.-]*$")?.is_match(name)
            && regex::Regex::new(r"^\d+\.\d+\.\d+(?:-[a-zA-Z0-9.-]+)?$")?.is_match(version),
        "Use package@x.y.z"
    );
    Ok(name)
}
fn stage(path: &Path, source: &str, options: Value) -> Result<(String, Revision)> {
    let local = Path::new(source);
    let mut entry = None;
    let mut source = source.to_owned();
    let mut pkg = path.to_owned();
    let mut default_name = String::new();
    if local.exists() {
        source = local.canonicalize()?.to_string_lossy().into_owned();
        if local.is_file() {
            ensure!(
                !crate::safe_files::is_link(&fs::symlink_metadata(local)?)
                    && local.metadata()?.len() < 16 * 1024 * 1024,
                "Invalid plugin entry"
            );
            let name = local.file_name().unwrap().to_string_lossy().into_owned();
            default_name = local.file_stem().unwrap().to_string_lossy().into_owned();
            fs::copy(local, path.join(&name))?;
            entry = Some(name);
        } else {
            snapshot(local, Some(path))?;
            default_name = local
                .file_name()
                .context("Invalid plugin folder")?
                .to_string_lossy()
                .into_owned();
        }
    } else {
        let name = pinned(&source)?;
        fs::write(
            path.join("package.json"),
            r#"{"private":true,"type":"module"}"#,
        )?;
        npm(path, Some(&source))?;
        pkg = path.join("node_modules").join(name);
    }
    let file = pkg.join("package.json");
    let manifest: Value = if file.is_file() {
        serde_json::from_slice(&fs::read(file)?)?
    } else {
        json!({})
    };
    let id = manifest["name"]
        .as_str()
        .unwrap_or(&default_name)
        .trim_start_matches('@')
        .replace(['/', '.'], "-")
        .to_ascii_lowercase();
    ensure!(identifier(&id, 44), "Invalid plugin ID");
    if pkg == path
        && manifest["dependencies"]
            .as_object()
            .is_some_and(|d| !d.is_empty())
        && !pkg.join("node_modules").exists()
    {
        for version in manifest["dependencies"].as_object().unwrap().values() {
            let v = version.as_str().context("Invalid dependency")?;
            ensure!(
                !v.contains([':', '/', '\\']) && !v.starts_with('.'),
                "Only registry dependencies are supported"
            );
        }
        npm(path, None)?;
    }
    let entry = entry
        .or_else(|| {
            [
                "/exports/.~1server",
                "/exports/.",
                "/exports",
                "/module",
                "/main",
                "/exports/./import",
                "/exports/./default",
            ]
            .iter()
            .find_map(|k| manifest.pointer(k)?.as_str().map(str::to_owned))
        })
        .or_else(|| {
            [
                "plugin.ts",
                "plugin.js",
                "index.ts",
                "index.js",
                "index.mjs",
            ]
            .into_iter()
            .find(|f| pkg.join(f).is_file())
            .map(str::to_owned)
        })
        .context("No server entry. TUI and graphical modules are unsupported")?;
    ensure!(
        Path::new(&entry).components().all(|c| matches!(
            c,
            std::path::Component::Normal(_) | std::path::Component::CurDir
        )) && matches!(
            Path::new(&entry).extension().and_then(|e| e.to_str()),
            Some("js" | "ts" | "mjs" | "cjs" | "mts")
        ),
        "Invalid JS/TS server entry"
    );
    let entry = pkg.join(entry);
    let code = fs::read_to_string(&entry)?;
    ensure!(
        !code.contains("@opencode/plugin/tui")
            && !code.contains("@opencode-ai/plugin/tui")
            && !code.contains("@opentui/"),
        "TUI and graphical plugin APIs are unsupported"
    );
    let relative = entry
        .strip_prefix(path)?
        .to_string_lossy()
        .replace('\\', "/");
    let version = manifest["version"].as_str().unwrap_or("local").to_owned();
    Ok((
        id,
        Revision {
            source,
            version,
            entry: relative,
            hash: snapshot(path, None)?,
            options,
            tools: Vec::new(),
        },
    ))
}
fn preview(id: &str, r: &Revision) -> String {
    trf!(
        "OpenCode · {id} {}\n{}\nSHA-256 {}\nДоступ к тексту запроса, аргументам и результатам инструментов, событиям, контексту и собственной папке. Вызовы с подтверждением. Нет доступа к сети, проекту, TUI и API провайдеров.",
        "OpenCode · {id} {}\n{}\nSHA-256 {}\nAccess to prompt text, tool arguments and results, events, context and private storage. Tool calls require consent. No network, host project, TUI or provider APIs.",
        r.version,
        r.source,
        r.hash
    )
}

fn add_native(
    root: &Path,
    dir: &Path,
    expected: Option<&str>,
    scope: Option<PathBuf>,
    settings: &mut Settings,
    review: &mut impl FnMut(&str) -> Result<bool>,
) -> Result<()> {
    checked_folder(dir)?;
    let source = dir.canonicalize()?;
    let id = if let Some(id) = expected {
        ensure!(
            settings
                .extensions
                .iter()
                .any(|g| g.id == id && g.workspace == scope),
            "No matching KarryCode extension to update"
        );
        id.to_owned()
    } else {
        let manifest = source.join(MANIFEST);
        let meta = fs::symlink_metadata(&manifest)?;
        ensure!(
            meta.is_file() && !crate::safe_files::is_link(&meta) && meta.len() <= MAX_PACKET,
            "Invalid extension.toml"
        );
        toml::from_str::<Manifest>(&fs::read_to_string(manifest)?)?.id
    };
    let package = Package::read(&source, &id)?;
    let previous = settings
        .extensions
        .iter()
        .find(|g| g.id == id && g.workspace == scope)
        .and_then(|g| installed(root, &id, &g.revision).ok());
    ensure!(
        !settings
            .plugins
            .iter()
            .any(|g| g.id == id && g.workspace == scope),
        "An OpenCode plugin already uses this ID"
    );
    ensure!(
        review(&format!(
            "KarryCode · {}\n{}",
            dir.display(),
            package.preview(previous.as_ref())
        ))?,
        "Installation declined"
    );
    package.test(&AtomicBool::new(false))?;
    let store = revisions(root);
    fs::create_dir_all(&store)?;
    checked_folder(&store)?;
    let target = store.join(format!("{id}-{}", package.revision));
    if !target.exists() {
        let temp = tempfile::tempdir_in(&store)?;
        for (name, data) in package.files.iter() {
            let to = temp.path().join(name);
            fs::create_dir_all(to.parent().unwrap())?;
            fs::write(to, data)?;
        }
        fs::rename(temp.path(), &target)?;
    }
    installed(root, &id, &package.revision)?;
    let grants = &mut settings.extensions;
    if let Some(g) = grants
        .iter_mut()
        .find(|g| g.id == id && g.workspace == scope)
    {
        if g.revision != package.revision {
            g.previous = Some(std::mem::replace(&mut g.revision, package.revision));
        }
        g.source = Some(source);
        if expected.is_none() {
            g.enabled = true;
        }
    } else {
        ensure!(grants.len() < MAX_GRANTS, "Too many extensions");
        grants.push(super::super::Grant {
            id,
            source: Some(source),
            workspace: scope,
            revision: package.revision,
            previous: None,
            enabled: true,
        });
    }
    Ok(())
}

fn add(
    root: &Path,
    source: &str,
    expected: Option<&str>,
    options: Value,
    scope: Option<PathBuf>,
    settings: &mut Settings,
    review: &mut impl FnMut(&str) -> Result<bool>,
) -> Result<()> {
    let local = Path::new(source);
    if local.join(MANIFEST).is_file() {
        return add_native(root, local, expected, scope, settings, review);
    }
    ensure!(
        !expected.is_some_and(|id| settings
            .extensions
            .iter()
            .any(|g| g.id == id && g.workspace == scope)),
        "Missing extension.toml"
    );
    let store = root.join("plugins");
    fs::create_dir_all(&store)?;
    checked_folder(&store)?;
    let temp = tempfile::tempdir_in(&store)?;
    let (id, r) = stage(temp.path(), source, options)?;
    if let Some(expected) = expected {
        ensure!(
            id == expected
                && settings
                    .plugins
                    .iter()
                    .any(|g| g.id == id && g.workspace == scope),
            "No matching OpenCode plugin to update"
        );
    }
    ensure!(
        !settings
            .extensions
            .iter()
            .any(|g| g.id == id && g.workspace == scope),
        "A KarryCode extension already uses this ID"
    );
    ensure!(review(&preview(&id, &r))?, "Installation declined");
    let target = store.join(&r.hash);
    if !target.exists() {
        fs::rename(temp.path(), &target)?;
    }
    ensure!(snapshot(&target, None)? == r.hash, "Revision changed");
    let mut g = super::Grant {
        id,
        workspace: scope,
        current: r,
        previous: None,
        enabled: true,
    };
    g.current.tools = Host::start(&target, &g, 1, &AtomicBool::new(false))?
        .tools
        .iter()
        .map(|(_, tool)| {
            (
                tool.name.clone(),
                tool.description
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .take(200)
                    .collect(),
            )
        })
        .collect();
    if let Some(old) = settings
        .plugins
        .iter_mut()
        .find(|p| p.id == g.id && p.workspace == g.workspace)
    {
        if old.current != g.current {
            old.previous = Some(std::mem::replace(&mut old.current, g.current));
        }
        if expected.is_none() {
            old.enabled = true;
        }
    } else {
        ensure!(settings.plugins.len() < MAX_GRANTS, "Too many plugins");
        settings.plugins.push(g);
    }
    Ok(())
}
fn check(dir: &Path, g: &super::Grant) -> Result<String> {
    let host = Host::start(dir, g, 1, &AtomicBool::new(false))?;
    Ok(format!(
        "{} {} · {}",
        g.id,
        g.current.version,
        host.tools
            .iter()
            .map(|(_, t)| t.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

fn entries(root: &Path, workspace: &Path, s: &Settings) -> Vec<(String, String, bool)> {
    let mut list = vec![];
    for g in &s.plugins {
        if g.workspace.as_deref().is_none_or(|p| p == workspace) {
            list.push((
                format!(
                    "{} {} · {} · OpenCode",
                    if g.enabled { "●" } else { "○" },
                    g.id,
                    g.current.version
                ),
                g.id.clone(),
                g.workspace.is_none(),
            ));
        }
    }
    for g in &s.extensions {
        if g.workspace.as_deref().is_none_or(|p| p == workspace) {
            let v = installed(root, &g.id, &g.revision)
                .map_or_else(|_| "?".into(), |p| p.manifest.version);
            list.push((
                format!(
                    "{} {} · {v} · KarryCode",
                    if g.enabled { "●" } else { "○" },
                    g.id
                ),
                g.id.clone(),
                g.workspace.is_none(),
            ));
        }
    }
    list.sort_by_key(|(label, _, global)| (label.starts_with('○'), *global));
    list
}
fn change(
    root: &Path,
    s: &mut Settings,
    scope: Option<PathBuf>,
    operation: &str,
    id: &str,
    review: &mut impl FnMut(&str) -> Result<bool>,
) -> Result<String> {
    if let Some(i) = s
        .plugins
        .iter()
        .position(|g| g.id == id && g.workspace == scope)
    {
        let g = &mut s.plugins[i];
        match operation {
            "check" => return check(&approved(root, &g.current)?, g),
            "enable" => {
                check(&approved(root, &g.current)?, g)?;
                g.enabled = true;
            }
            "disable" => g.enabled = false,
            "remove" => {
                s.plugins.remove(i);
            }
            "rollback" => {
                let prev = g.previous.clone().context("No previous revision")?;
                ensure!(review(&preview(&g.id, &prev))?, "Declined");
                ensure!(
                    snapshot(&approved(root, &prev)?, None)? == prev.hash,
                    "Revision changed"
                );
                g.previous = Some(std::mem::replace(&mut g.current, prev));
                g.enabled = true;
            }
            "update" => {
                let current = g.current.clone();
                add(
                    root,
                    &current.source,
                    Some(id),
                    current.options,
                    scope,
                    s,
                    review,
                )?;
            }
            _ => bail!("Unknown plugin operation"),
        }
    } else {
        let i = s
            .extensions
            .iter()
            .position(|g| g.id == id && g.workspace == scope)
            .context("No plugin with this ID and scope")?;
        let g = &mut s.extensions[i];
        match operation {
            "check" => return installed(root, id, &g.revision)?.test(&AtomicBool::new(false)),
            "enable" => {
                installed(root, id, &g.revision)?;
                g.enabled = true;
            }
            "disable" => g.enabled = false,
            "remove" => {
                s.extensions.remove(i);
            }
            "rollback" => {
                let rev = g.previous.clone().context("No previous revision")?;
                let package = installed(root, id, &rev)?;
                ensure!(review(&package.preview(None))?, "Declined");
                g.previous = Some(std::mem::replace(&mut g.revision, rev));
                g.enabled = true;
            }
            "update" => {
                let source = g.source.clone().context(tr!(
                    "Неизвестен источник. Укажи каталог в plugin update ID ПУТЬ.",
                    "Unknown source. Use plugin update ID PATH."
                ))?;
                add_native(root, &source, Some(id), scope, s, review)?;
            }
            _ => bail!("Unknown plugin operation"),
        }
    }
    Ok(format!("{operation} {id} · OK"))
}

fn split_npm_spec(spec: &str) -> Option<(&str, Option<&str>)> {
    if spec.is_empty()
        || spec.starts_with('.')
        || spec.starts_with('/')
        || spec.starts_with('\\')
        || spec.starts_with("file:")
        || spec.contains("..")
    {
        return None;
    }
    let (name, version) = if let Some(rest) = spec.strip_prefix('@') {
        let slash = rest.find('/')?;
        let after_slash = &rest[slash + 1..];
        if let Some(at) = after_slash.find('@') {
            let split = 1 + slash + 1 + at;
            (&spec[..split], Some(&spec[split + 1..]))
        } else {
            (spec, None)
        }
    } else if let Some((name, version)) = spec.split_once('@') {
        (name, Some(version))
    } else {
        (spec, None)
    };
    let valid_name = regex::Regex::new(r"^(?:@[a-z0-9_-][a-z0-9_.-]*/)?[a-z0-9_][a-z0-9_.-]*$")
        .ok()?
        .is_match(name);
    valid_name.then_some((name, version))
}

fn read_package_meta(dir: &Path) -> Option<(String, String)> {
    checked_folder(dir).ok()?;
    let manifest = dir.join("package.json");
    let meta = fs::symlink_metadata(&manifest).ok()?;
    if !meta.is_file() || crate::safe_files::is_link(&meta) || meta.len() > MAX_PACKET {
        return None;
    }
    let raw = fs::read(&manifest).ok()?;
    let value: Value = serde_json::from_slice(&raw).ok()?;
    let name = value["name"].as_str()?.to_owned();
    let version = value["version"].as_str().unwrap_or("local").to_owned();
    Some((name, version))
}

fn pkg_node_modules_dir(base: &Path, pkg_name: &str) -> Option<PathBuf> {
    let nm = base.join("node_modules");
    checked_folder(&nm).ok()?;
    let dir = if let Some((scope, name)) = pkg_name.split_once('/') {
        let scope_dir = nm.join(scope);
        checked_folder(&scope_dir).ok()?;
        scope_dir.join(name)
    } else {
        nm.join(pkg_name)
    };
    let (found_name, _) = read_package_meta(&dir)?;
    (found_name == pkg_name).then_some(dir)
}

fn resolve_cached_package(
    spec: &str,
    config: &Path,
    cache: &Path,
    workspace: &Path,
) -> Option<PathBuf> {
    let (pkg_name, requested_ver) = split_npm_spec(spec)?;
    let version_matches = |dir: &Path| {
        let Some((name, ver)) = read_package_meta(dir) else {
            return false;
        };
        name == pkg_name
            && match requested_ver {
                None | Some("latest" | "*") => true,
                Some(req) => ver == req,
            }
    };

    // 1. OpenCode npm cache layout:
    //    <cache>/npm/<pkg>@latest/<timestamp>/node_modules/<pkg>
    //    <cache>/npm/<pkg>@<ver>/<timestamp>/node_modules/<pkg>
    let npm_cache = cache.join("npm");
    if checked_folder(&npm_cache).is_ok() {
        let mut spec_dirs = Vec::new();
        let encoded_name = pkg_name.replace('/', "+");
        let encoded_spec = spec.replace('/', "+");
        let exact_candidates = [
            spec.to_owned(),
            encoded_spec,
            format!("{pkg_name}@latest"),
            format!("{encoded_name}@latest"),
            pkg_name.to_owned(),
            encoded_name.clone(),
        ];
        for cand in &exact_candidates {
            let dir = npm_cache.join(cand);
            if checked_folder(&dir).is_ok() && !spec_dirs.contains(&dir) {
                spec_dirs.push(dir);
            }
        }
        if let Ok(entries) = fs::read_dir(&npm_cache) {
            let prefix_a = format!("{pkg_name}@");
            let prefix_b = format!("{encoded_name}@");
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(name) = entry.file_name().to_str()
                    && (name.starts_with(&prefix_a) || name.starts_with(&prefix_b))
                    && checked_folder(&path).is_ok()
                    && !spec_dirs.contains(&path)
                {
                    spec_dirs.push(path);
                }
            }
        }
        for spec_dir in spec_dirs {
            if let Some(dir) = pkg_node_modules_dir(&spec_dir, pkg_name)
                && version_matches(&dir)
            {
                return Some(dir);
            }
            if let Ok(entries) = fs::read_dir(&spec_dir) {
                let mut children: Vec<(u128, String, PathBuf)> = entries
                    .flatten()
                    .filter_map(|entry| {
                        let path = entry.path();
                        checked_folder(&path).ok()?;
                        let name = entry.file_name().to_str()?.to_owned();
                        let num = name.parse::<u128>().unwrap_or(0);
                        Some((num, name, path))
                    })
                    .collect();
                children.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
                for (_, _, child) in children {
                    if let Some(dir) = pkg_node_modules_dir(&child, pkg_name)
                        && version_matches(&dir)
                    {
                        return Some(dir);
                    }
                }
            }
        }
    }

    // 2. Direct node_modules under OpenCode cache, config, or project .opencode
    for base in [
        cache.to_owned(),
        config.to_owned(),
        workspace.join(".opencode"),
    ] {
        if let Some(dir) = pkg_node_modules_dir(&base, pkg_name)
            && version_matches(&dir)
        {
            return Some(dir);
        }
    }
    None
}

fn resolve_manifest_pinned(
    spec: &str,
    config: &Path,
    cache: &Path,
    workspace: &Path,
) -> Option<String> {
    let (pkg_name, requested_ver) = split_npm_spec(spec)?;
    if !matches!(requested_ver, None | Some("latest" | "*")) {
        return None;
    }
    for base in [
        config.to_owned(),
        cache.to_owned(),
        workspace.join(".opencode"),
    ] {
        let path = base.join("package.json");
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || crate::safe_files::is_link(&meta) || meta.len() > MAX_PACKET {
            continue;
        }
        let Ok(raw) = fs::read(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&raw) else {
            continue;
        };
        if let Some(ver) = value["dependencies"][pkg_name]
            .as_str()
            .map(|v| v.trim().trim_start_matches(['^', '~', '=']))
        {
            let candidate = format!("{pkg_name}@{ver}");
            if pinned(&candidate).is_ok() {
                return Some(candidate);
            }
        }
    }
    None
}

fn scan_local_plugin_dirs(base: &Path, items: &mut Vec<(String, Value)>) {
    for sub in ["plugins", "plugin"] {
        let dir = base.join(sub);
        if checked_folder(&dir).is_err() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if crate::safe_files::is_link(&meta) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let valid = if meta.is_file() {
                !name.ends_with(".d.ts")
                    && !name.contains(".test.")
                    && !name.contains(".spec.")
                    && matches!(
                        path.extension().and_then(|e| e.to_str()),
                        Some("js" | "ts" | "mjs" | "cjs" | "mts")
                    )
            } else if meta.is_dir() {
                path.join("package.json").is_file()
                    || [
                        "plugin.ts",
                        "plugin.js",
                        "index.ts",
                        "index.js",
                        "index.mjs",
                    ]
                    .iter()
                    .any(|entry| path.join(entry).is_file())
            } else {
                false
            };
            if valid {
                let candidate = (path.to_string_lossy().into_owned(), json!({}));
                if !items.iter().any(|(src, _)| src == &candidate.0) {
                    items.push(candidate);
                }
            }
        }
    }
}

fn opencode_config_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        let p = PathBuf::from(xdg);
        if p.is_absolute() {
            dirs.push(p.join("opencode"));
        }
    }
    let default_cfg = platform::home().join(".config/opencode");
    if !dirs.contains(&default_cfg) {
        dirs.push(default_cfg);
    }
    let dot_dir = platform::home().join(".opencode");
    if !dirs.contains(&dot_dir) {
        dirs.push(dot_dir);
    }
    dirs
}

fn opencode_cache_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
        let p = PathBuf::from(xdg);
        if p.is_absolute() {
            dirs.push(p.join("opencode"));
        }
    }
    let default_cache = platform::home().join(".cache/opencode");
    if !dirs.contains(&default_cache) {
        dirs.push(default_cache);
    }
    #[cfg(windows)]
    if let Some(local_app) = std::env::var_os("LOCALAPPDATA") {
        let p = PathBuf::from(local_app);
        if p.is_absolute() {
            let candidate = p.join("opencode");
            if !dirs.contains(&candidate) {
                dirs.push(candidate);
            }
        }
    }
    dirs
}

fn imports(workspace: &Path) -> Result<Vec<(String, Value)>> {
    let caches = opencode_cache_dirs();
    let mut all = Vec::new();
    for config in opencode_config_dirs() {
        for item in imports_from_with_caches(workspace, &config, &caches)? {
            if !all.contains(&item) {
                all.push(item);
            }
        }
    }
    Ok(all)
}

#[cfg(test)]
fn imports_from(workspace: &Path, config: &Path) -> Result<Vec<(String, Value)>> {
    imports_from_with_caches(workspace, config, &[])
}

#[cfg(test)]
fn imports_from_with_cache(
    workspace: &Path,
    config: &Path,
    cache: &Path,
) -> Result<Vec<(String, Value)>> {
    imports_from_with_caches(workspace, config, &[cache.to_owned()])
}

fn imports_from_with_caches(
    workspace: &Path,
    config: &Path,
    caches: &[PathBuf],
) -> Result<Vec<(String, Value)>> {
    let mut items = Vec::new();
    let comments = regex::Regex::new(r#"(?s)"(?:\\.|[^"\\])*"|//[^\r\n]*|/\*.*?\*/"#)?;
    let trailing = regex::Regex::new(r#""(?:\\.|[^"\\])*"|,\s*([\]}])"#)?;
    for folder in [
        config.to_owned(),
        workspace.to_owned(),
        workspace.join(".opencode"),
    ] {
        for name in ["opencode.json", "opencode.jsonc"] {
            let path = folder.join(name);
            if !path.is_file() {
                continue;
            }
            let meta = fs::symlink_metadata(&path)?;
            ensure!(
                !crate::safe_files::is_link(&meta) && meta.len() <= MAX_PACKET,
                "Invalid OpenCode configuration file"
            );
            let raw = fs::read_to_string(path)?;
            let clean = comments.replace_all(&raw, |c: &regex::Captures<'_>| {
                if c[0].starts_with('/') {
                    String::new()
                } else {
                    c[0].to_owned()
                }
            });
            let clean = trailing.replace_all(&clean, |c: &regex::Captures<'_>| {
                c.get(1)
                    .unwrap_or_else(|| c.get(0).unwrap())
                    .as_str()
                    .to_owned()
            });
            let value: Value = serde_json::from_str(&clean)?;
            for key in ["plugin", "plugins"] {
                for item in value[key].as_array().into_iter().flatten() {
                    let Some(raw_source) = item
                        .as_str()
                        .or_else(|| item.get(0)?.as_str())
                        .or_else(|| item["source"].as_str())
                        .or_else(|| item["name"].as_str())
                    else {
                        continue;
                    };
                    let options = item
                        .get(1)
                        .cloned()
                        .or_else(|| item.get("options").cloned())
                        .unwrap_or(json!({}));
                    let source = if raw_source.starts_with("file:") {
                        url::Url::parse(raw_source)?
                            .to_file_path()
                            .map_err(|_| anyhow::anyhow!("Invalid file URL"))?
                            .to_string_lossy()
                            .into_owned()
                    } else if raw_source.starts_with('.') {
                        folder.join(raw_source).to_string_lossy().into_owned()
                    } else if let Some(cached) = caches
                        .iter()
                        .find_map(|c| resolve_cached_package(raw_source, config, c, workspace))
                        .or_else(|| {
                            resolve_cached_package(
                                raw_source,
                                config,
                                &config.join(".nonexistent-cache"),
                                workspace,
                            )
                        })
                    {
                        cached.to_string_lossy().into_owned()
                    } else if let Some(pinned_spec) = caches
                        .iter()
                        .find_map(|c| resolve_manifest_pinned(raw_source, config, c, workspace))
                        .or_else(|| {
                            resolve_manifest_pinned(
                                raw_source,
                                config,
                                &config.join(".nonexistent-cache"),
                                workspace,
                            )
                        })
                    {
                        pinned_spec
                    } else {
                        raw_source.into()
                    };
                    let entry = (source, options);
                    if !items.contains(&entry) {
                        items.push(entry);
                    }
                }
            }
        }
    }
    scan_local_plugin_dirs(config, &mut items);
    scan_local_plugin_dirs(&workspace.join(".opencode"), &mut items);
    Ok(items)
}

fn import_display_label(source: &str) -> String {
    let path = Path::new(source);
    if path.is_dir()
        && let Some((name, version)) = read_package_meta(path)
    {
        return trf!(
            "{name} {version} · локальный пакет",
            "{name} {version} · local package"
        );
    }
    if path.is_file()
        && let Some(name) = path.file_name().and_then(|n| n.to_str())
    {
        return format!("{name} · {source}");
    }
    source.to_owned()
}
pub(in crate::native) fn menu(
    screen: &mut Screen,
    root: &Path,
    workspace: &Path,
    s: &mut Settings,
    hub: &mut crate::native::mcp::Hub,
) -> Result<bool> {
    let list = entries(root, workspace, s);
    let mut rows = vec![
        tr!("+ Добавить", " + Add").into(),
        tr!("Импорт из OpenCode", "Import from OpenCode").into(),
    ];
    rows.extend(list.iter().map(|(label, _, global)| {
        format!(
            "{label} · {}",
            if *global {
                tr!("профиль", "profile")
            } else {
                tr!("проект", "project")
            }
        )
    }));
    let Some(choice) = screen.choose(tr!("Плагины", "Plugins"), &rows)? else {
        return Ok(false);
    };
    if choice < 2 {
        let (source, opts) = if choice == 0 {
            let Some(source) = screen.ask_text(
                tr!("Путь или пакет@версия", "Path or package@version"),
                false,
            )?
            else {
                return Ok(false);
            };
            (source, json!({}))
        } else {
            enum OpenCodeEntry {
                Plugin(String, Value),
                Mcp(crate::native::mcp::Candidate, bool),
            }
            let plugin_candidates = imports(workspace)?;
            let mcp_candidates = hub.opencode_import_candidates(workspace);
            let mut entries_list = Vec::new();
            let mut labels = Vec::new();
            for (src, opts) in plugin_candidates {
                labels.push(import_display_label(&src));
                entries_list.push(OpenCodeEntry::Plugin(src, opts));
            }
            for (candidate, connected) in mcp_candidates {
                let label = if connected {
                    trf!(
                        "{} · MCP OpenCode · подключён",
                        "{} · OpenCode MCP · connected",
                        candidate.name
                    )
                } else {
                    trf!("{} · MCP OpenCode", "{} · OpenCode MCP", candidate.name)
                };
                labels.push(label);
                entries_list.push(OpenCodeEntry::Mcp(candidate, connected));
            }
            ensure!(
                !entries_list.is_empty(),
                "{}",
                tr!(
                    "В конфигурации OpenCode нет плагинов и MCP-серверов.",
                    "No OpenCode plugins or MCP servers configured."
                )
            );
            let Some(i) = screen.choose("OpenCode", &labels)? else {
                return Ok(false);
            };
            match entries_list.swap_remove(i) {
                OpenCodeEntry::Mcp(candidate, connected) => {
                    if connected {
                        screen.notice(&trf!(
                            "MCP-сервер «{}» уже подключён (управление в /mcp).",
                            "MCP server \"{}\" is already connected (manage in /mcp).",
                            candidate.name
                        ));
                        return Ok(false);
                    }
                    let title = trf!(
                        "Импортировать MCP-сервер «{}»?",
                        "Import MCP server \"{}\"?",
                        candidate.name
                    );
                    if !screen.review(&title, &candidate.import_preview())? {
                        return Ok(false);
                    }
                    screen.busy(tr!("Запускаю MCP-серверы…", "Starting MCP servers…"))?;
                    match hub.import(workspace, &[candidate]) {
                        Ok(message) => screen.notice(&message),
                        Err(error) => screen.notice(&format!("{error:#}")),
                    }
                    return Ok(false);
                }
                OpenCodeEntry::Plugin(mut source, opts) => {
                    if !Path::new(source.trim()).exists() && pinned(source.trim()).is_err() {
                        let prompt = trf!(
                            "Плагин «{source}» не найден в кэше OpenCode — укажи пакет@версия или путь",
                            "Plugin \"{source}\" not in OpenCode cache — enter package@version or path"
                        );
                        let Some(manual) = screen.ask_text(&prompt, false)? else {
                            return Ok(false);
                        };
                        source = manual;
                    }
                    (source, opts)
                }
            }
        };
        let Some(scope) = screen.choose(
            tr!("Область", "Scope"),
            &[
                tr!("Проект", "Project").into(),
                tr!("Профиль", "Profile").into(),
            ],
        )?
        else {
            return Ok(false);
        };
        add(
            root,
            source.trim(),
            None,
            opts,
            (scope == 0).then(|| workspace.to_owned()),
            s,
            &mut |info| screen.review(tr!("Установить плагин?", "Install plugin?"), info),
        )?;
    } else {
        let (_, id, global) = &list[choice - 2];
        let labels = [
            tr!("Проверить", "Check"),
            tr!("Включить", "Enable"),
            tr!("Отключить", "Disable"),
            tr!("Обновить", "Update"),
            tr!("Откатить", "Roll back"),
            tr!("Удалить", "Remove"),
        ]
        .map(str::to_owned);
        let Some(index) = screen.choose(id, &labels)? else {
            return Ok(false);
        };
        let op = ["check", "enable", "disable", "update", "rollback", "remove"][index];
        let scope = (!global).then(|| workspace.to_owned());
        let missing_source = op == "update"
            && s.extensions.iter().any(|g| {
                g.id == *id
                    && g.workspace == scope
                    && g.source
                        .as_ref()
                        .is_none_or(|p| !p.join(MANIFEST).is_file())
            });
        let report = if missing_source {
            let Some(path) = screen.ask_text(
                tr!(
                    "Каталог с extension.toml",
                    "Folder containing extension.toml"
                ),
                false,
            )?
            else {
                return Ok(false);
            };
            add_native(
                root,
                Path::new(path.trim()),
                Some(id),
                scope,
                s,
                &mut |info| screen.review(tr!("Обновить расширение?", "Update extension?"), info),
            )?;
            trf!("Расширение {id} обновлено", "Updated {id}")
        } else {
            change(root, s, scope, op, id, &mut |info| {
                screen.review(tr!("Применить?", "Apply?"), info)
            })?
        };
        screen.report(id, &report)?;
        return Ok(index != 0);
    }
    Ok(true)
}

pub(crate) fn cli(mut args: Vec<String>) -> Result<()> {
    platform::require_standard_user()?;
    let root = platform::app_dir()?;
    let workspace = std::env::current_dir()?.canonicalize()?;
    let yes = args.iter().any(|a| a == "--yes");
    let global = args.iter().any(|a| a == "--global");
    args.retain(|a| a != "--yes" && a != "--global");
    let scope = (!global).then(|| workspace.clone());
    let mut profile = Profile::open(&root, std::io::stdin().is_terminal())?;
    let (mut state, _) = native::agent::load_start_state(profile.work.path(), false)?;
    let s = &mut state.settings;
    let mut review = |info: &str| -> Result<bool> {
        eprintln!("{}", native::ui::sanitize_text(info));
        Ok(yes
            || std::io::stdin().is_terminal()
                && crate::ask("Install approved revision? [y/N] ")?.eq_ignore_ascii_case("y"))
    };
    let command = args.first().map_or("", String::as_str);
    match command {
        "list" => {
            for (label, _, global) in entries(&root, &workspace, s) {
                println!("{label} · {}", if global { "global" } else { "project" });
            }
        }
        "add" => add(
            &root,
            args.get(1).context("Provide a path or package@version")?,
            None,
            json!({}),
            scope,
            s,
            &mut review,
        )?,
        "update" if args.len() == 3 => {
            let options = s
                .plugins
                .iter()
                .find(|g| g.id == args[1] && g.workspace == scope)
                .map_or_else(|| json!({}), |g| g.current.options.clone());
            add(
                &root,
                &args[2],
                Some(&args[1]),
                options,
                scope,
                s,
                &mut review,
            )?;
        }
        "check" | "enable" | "disable" | "remove" | "rollback" | "update" => println!(
            "{}",
            change(
                &root,
                s,
                scope,
                command,
                args.get(1).context("Provide a plugin ID")?,
                &mut review
            )?
        ),
        _ => bail!(
            "karrycode plugin add|list|enable|disable|update|remove|check|rollback [source or id] [--global] [--yes]"
        ),
    }
    if !matches!(command, "list" | "check") {
        native::save(profile.work.path(), &state)?;
        profile.save()?;
    }
    profile.close()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(path: &Path) -> Result<super::super::Grant> {
        let dir = tempfile::tempdir()?;
        let (id, current) = stage(dir.path(), path.to_str().unwrap(), json!({}))?;
        Ok(super::super::Grant {
            id,
            current,
            previous: None,
            enabled: true,
            workspace: None,
        })
    }
    #[test]
    fn imports_are_read_only_and_resolve_local_sources_in_their_config_folder() -> Result<()> {
        let home = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let directory = project.path().join(".opencode");
        fs::create_dir(&directory)?;
        fs::write(
            home.path().join("opencode.json"),
            r#"{"plugin":["example@1.2.3"]}"#,
        )?;
        fs::write(
            directory.join("opencode.jsonc"),
            r#"{
          // Keep comma and URL inside the literal
          "plugin":[["./hello.ts",{"value":"https://example.test/x,]",}],],
        }"#,
        )?;
        let items = imports_from(project.path(), home.path())?;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0], ("example@1.2.3".to_owned(), json!({})));
        assert_eq!(Path::new(&items[1].0), directory.join("hello.ts"));
        assert_eq!(items[1].1["value"], "https://example.test/x,]");
        assert!(!directory.join("node_modules").exists());
        Ok(())
    }

    #[test]
    fn imports_support_plural_plugins_key_opencode_cache_and_local_plugin_dirs() -> Result<()> {
        let config = tempfile::tempdir()?;
        let cache = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;

        // Plural "plugins" key with unpinned package name (like OpenCode's real config)
        fs::write(
            config.path().join("opencode.jsonc"),
            r#"{"plugins":["context-mode","pinned-in-pkg"]}"#,
        )?;
        // OpenCode npm cache with two timestamps -> must pick the newer one
        let older = cache
            .path()
            .join("npm/context-mode@latest/1000/node_modules/context-mode");
        let newer = cache
            .path()
            .join("npm/context-mode@latest/2000/node_modules/context-mode");
        fs::create_dir_all(&older)?;
        fs::create_dir_all(&newer)?;
        fs::write(
            older.join("package.json"),
            r#"{"name":"context-mode","version":"2.0.0"}"#,
        )?;
        fs::write(
            newer.join("package.json"),
            r#"{"name":"context-mode","version":"2.2.22"}"#,
        )?;
        // Uncached package pinned via config/package.json dependencies
        fs::write(
            config.path().join("package.json"),
            r#"{"dependencies":{"pinned-in-pkg":"^1.4.2"}}"#,
        )?;
        // Auto-loaded local plugin file in .config/opencode/plugins/
        let plugins_dir = config.path().join("plugins");
        fs::create_dir_all(&plugins_dir)?;
        let local_file = plugins_dir.join("custom-hook.ts");
        fs::write(&local_file, "export default {}")?;

        let items = imports_from_with_cache(project.path(), config.path(), cache.path())?;
        assert_eq!(items.len(), 3);
        assert_eq!(Path::new(&items[0].0), newer);
        assert_eq!(items[1].0, "pinned-in-pkg@1.4.2");
        assert_eq!(Path::new(&items[2].0), local_file);
        assert!(import_display_label(&items[0].0).contains("context-mode 2.2.22"));
        Ok(())
    }

    #[test]
    fn gui_only_plugins_are_rejected_before_review_or_execution() -> Result<()> {
        let project = tempfile::tempdir()?;
        let root = tempfile::tempdir()?;
        let source = project.path().join("widget.ts");
        fs::write(
            &source,
            "import {ui} from '@opencode-ai/plugin/tui'; export default ui",
        )?;
        let mut settings = Settings::default();
        let err = add(
            root.path(),
            source.to_str().unwrap(),
            None,
            json!({}),
            None,
            &mut settings,
            &mut |_| panic!("Should not offer a GUI plugin for installation"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("TUI"));
        assert!(settings.plugins.is_empty());
        Ok(())
    }

    #[test]
    fn native_update_rechecks_identity_scope_and_review_after_reload() -> Result<()> {
        let source = tempfile::tempdir()?;
        let root = tempfile::tempdir()?;
        let path = source.path();
        let write = |id: &str, version: &str| {
            fs::write(
                path.join(MANIFEST),
                format!("format=1\nid='{id}'\nversion='{version}'\n"),
            )
        };
        fs::create_dir_all(path.join("skills/count"))?;
        fs::write(
            path.join("skills/count/SKILL.md"),
            "---\nname: count\n---\nCount words.",
        )?;
        write("words", "1.0.0")?;
        let mut s = Settings::default();
        add_native(root.path(), path, None, None, &mut s, &mut |_| Ok(true))?;
        let original = s.extensions[0].revision.clone();
        s.extensions[0].enabled = false;
        s.extensions = serde_json::from_slice(&serde_json::to_vec(&s.extensions)?)?;
        let update = |s: &mut Settings, approve: bool| {
            change(root.path(), s, None, "update", "words", &mut |_| {
                Ok(approve)
            })
        };
        write("other", "2.0.0")?;
        assert!(update(&mut s, true).is_err());
        write("words", "2.0.0")?;
        assert!(update(&mut s, false).is_err());
        assert_eq!(s.extensions[0].revision, original);
        update(&mut s, true)?;
        assert!(!s.extensions[0].enabled);
        assert_ne!(s.extensions[0].revision, original);
        assert_eq!(s.extensions[0].previous.as_ref(), Some(&original));
        change(root.path(), &mut s, None, "rollback", "words", &mut |_| {
            Ok(true)
        })?;
        assert_eq!(s.extensions[0].revision, original);
        Ok(())
    }

    #[test]
    fn disabled_project_plugin_shadows_global_and_hash_covers_code() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("index.ts");
        fs::write(&file, "export default {setup(){}}")?;
        let global = fixture(dir.path())?;
        let mut local = global.clone();
        local.enabled = false;
        local.workspace = Some(dir.path().into());
        assert!(selected(&[global.clone(), local], dir.path()).is_empty());
        fs::write(file, "changed")?;
        assert_ne!(snapshot(dir.path(), None)?, global.current.hash);
        assert!(pinned("@scope/package@1.2.3").is_ok());
        for bad in ["pkg", "pkg@latest", "--script@1.2.3", "../pkg@1.2.3"] {
            assert!(pinned(bad).is_err());
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires Node 24 and OS isolation"]
    fn server_plugin_isolation_and_recovery() -> Result<()> {
        let dir = tempfile::Builder::new().prefix("sample").tempdir()?;
        let root = tempfile::tempdir()?;
        let outside = root.path().join("host.txt");
        fs::write(&outside, "synthetic")?;
        fs::write(
            dir.path().join("index.ts"),
            r#"
            import {Plugin} from '@opencode/plugin'
            import fs from 'node:fs'
            export default Plugin.define({async setup(ctx:any){
                let count:number=0
                await ctx.session.hook("prompt",()=>count++)
                let ended = false
                const stop = new AbortController()
                void (async () => {
                    for await(const e of ctx.event.subscribe({types:["session.step.ended"],signal:stop.signal})) {
                        ended = e.data.sessionID === "1"
                    }
                })()
                await ctx.session.hook("compaction",p=>p.context.push(ended?"finished":"waiting"))
                await ctx.tool.hook("execute.before",i=>{i.input.path="sample.txt"})
                await ctx.tool.hook("execute.after",i=>{i.result.content[0].text+=" received"})

                await ctx.tool.transform(e=>e.add({name:"check",input:{type:"object"},execute:async p=>{
                    if (p.crash) process.exit(1)
                    if (p.block) await new Promise(()=>{})
                    if (process.env.KARRY_SYNTHETIC_KEY) throw Error("environment leaked")
                    try {
                        fs.readFileSync(p.outside)
                        throw Error("host file accessible")
                    } catch (e) {
                        if (!["ERR_ACCESS_DENIED","EPERM","EACCES","ENOENT"].includes(e.code)) throw e
                    }
                    if (p.ask) await ctx.permission.assert({action:p.ask})
                    return {content:String(count)}
                }}))
                return ()=>stop.abort()
            }})
        "#,
        )?;
        let grant = fixture(dir.path())?;
        let cancel = AtomicBool::new(false);
        let mut a = Host::start(dir.path(), &grant, 1, &cancel)?;
        let mut b = Host::start(dir.path(), &grant, 2, &cancel)?;
        let params = json!({"name":"check","input":{"outside":outside}});
        a.rpc("prompt", json!({"text":"test"}), &cancel, false)?;
        let edited = a.rpc(
            "before",
            json!({"tool":"read","input":{"path":"a"}}),
            &cancel,
            false,
        )?;
        assert_eq!(edited["path"], "sample.txt");
        assert_eq!(
            a.rpc(
                "after",
                json!({"tool":"read","input":edited,"output":"text"}),
                &cancel,
                false
            )?,
            "text received"
        );
        a.rpc(
            "event",
            json!({"type":"session.step.ended"}),
            &cancel,
            false,
        )?;
        assert_eq!(a.rpc("compaction", json!({}), &cancel, false)?, "finished");
        assert_eq!(b.rpc("compaction", json!({}), &cancel, false)?, "waiting");
        let mut request = params.clone();
        request["input"]["ask"] = json!("shell");
        assert!(a.rpc("execute", request.clone(), &cancel, true).is_err());
        request["input"]["ask"] = json!("check");
        assert_eq!(a.rpc("execute", request, &cancel, true)?, "1");
        assert_eq!(a.rpc("execute", params.clone(), &cancel, true)?, "1");
        assert_eq!(b.rpc("execute", params.clone(), &cancel, true)?, "0");
        assert!(
            a.rpc(
                "execute",
                json!({"name":"check","input":{"crash":true}}),
                &cancel,
                true
            )
            .is_err()
        );
        assert!(a.ended());
        let mut fresh = Host::start(dir.path(), &grant, 1, &cancel)?;
        assert_eq!(fresh.rpc("execute", params, &cancel, true)?, "0");
        cancel.store(true, Ordering::Release);
        assert!(
            fresh
                .rpc(
                    "execute",
                    json!({"name":"check","input":{"block":true}}),
                    &cancel,
                    true
                )
                .unwrap_err()
                .is::<Canceled>()
        );
        fs::write(
            dir.path().join("index.ts"),
            "export default async()=>({tool:{legacy:{args:{},execute:async()=> 'legacy-ok'}}})",
        )?;
        let grant = fixture(dir.path())?;
        let cancel = AtomicBool::new(false);
        let mut legacy = Host::start(dir.path(), &grant, 3, &cancel)?;
        assert_eq!(
            legacy.rpc(
                "execute",
                json!({"name":"legacy","input":{}}),
                &cancel,
                true
            )?,
            "legacy-ok"
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires Node 24, an installed original context-mode 2.2.22 and OS isolation"]
    fn context_mode_original_package() -> Result<()> {
        let source = PathBuf::from(
            std::env::var_os("KARRY_TEST_CONTEXT_MODE")
                .context("KARRY_TEST_CONTEXT_MODE must point at context-mode 2.2.22")?,
        );
        let root = tempfile::tempdir()?;
        let mut settings = Settings::default();
        add(
            root.path(),
            source.to_str().unwrap(),
            None,
            json!({}),
            None,
            &mut settings,
            &mut |_| Ok(true),
        )?;
        let g = &settings.plugins[0];
        assert_eq!(g.current.version, "2.2.22");
        assert!(
            tool_summaries(&settings.plugins, root.path()).any(|(name, _)| name == "ctx_index")
        );
        let cancel = AtomicBool::new(false);
        let mut host = Host::start(&approved(root.path(), &g.current)?, g, 42, &cancel)?;
        let names = host
            .tools
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        for required in ["ctx_index", "ctx_search", "ctx_execute", "ctx_stats"] {
            assert!(names.contains(&required));
        }
        host.rpc(
            "prompt",
            json!({"text":"Synthetic project question"}),
            &cancel,
            false,
        )?;
        let extra = host.rpc("context", json!({}), &cancel, false)?;
        ensure!(
            extra.as_str().unwrap_or("").contains("ctx_execute"),
            "Missing context injection"
        );
        host.rpc(
            "before",
            json!({"tool":"read","input":{"path":"sample.txt"},"id":"read1"}),
            &cancel,
            false,
        )?;
        host.rpc("after",json!({"tool":"read","input":{"path":"sample.txt"},"id":"read1","output":"example","failed":false}),&cancel,false)?;
        host.rpc(
            "event",
            json!({"type":"session.step.ended"}),
            &cancel,
            false,
        )?;
        let index=host.rpc("execute",json!({"name":"ctx_index","input":{"content":"A turquoise marmot enjoys strawberry jam.","source":"fixture"}}),&cancel,true)?;
        // Also exercise a secondary permission.assert (`read`) from ctx_index with a relative file inside the isolated dir.
        fs::write(
            host.work.join("note.md"),
            "Amber foxes prefer blueberry pie.",
        )?;
        let indexed_path = host.rpc(
            "execute",
            json!({"name":"ctx_index","input":{"path":"note.md","source":"file-fixture"}}),
            &cancel,
            true,
        )?;
        let hits = host.rpc(
            "execute",
            json!({"name":"ctx_search","input":{"queries":["turquoise","blueberry"]}}),
            &cancel,
            true,
        )?;
        ensure!(
            hits.to_string().contains("strawberry") && hits.to_string().contains("blueberry"),
            "Index roundtrip: {index}, {indexed_path}, {hits}"
        );
        host.rpc("compaction", json!({}), &cancel, false)?;
        fn sqlite(dir: &Path) -> Result<bool> {
            for f in fs::read_dir(dir)? {
                let f = f?;
                if f.file_type()?.is_dir() && f.file_name() != "package" && sqlite(&f.path())? {
                    return Ok(true);
                }
                if f.file_type()?.is_file()
                    && f.path()
                        .extension()
                        .is_some_and(|s| s == "db" || s == "sqlite" || s == "sqlite3")
                {
                    let mut head = [0; 16];
                    if fs::File::open(f.path())?.read_exact(&mut head).is_ok()
                        && head == *b"SQLite format 3\0"
                    {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
        ensure!(sqlite(&host.work)?, "No SQLite database");
        Ok(())
    }
}

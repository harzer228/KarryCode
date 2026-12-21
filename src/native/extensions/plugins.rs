//! Server plugins run in private per-tab AppContainers / bubblewrap workspaces.
//! The mailbox carries bounded JSON-RPC messages, never host paths or provider credentials.
use super::{
    super::{sandbox, settings::Settings},
    *,
};
use serde_json::json;
use std::{
    process::Command,
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};
mod install;
pub(crate) use install::cli;
pub(in crate::native) use install::menu;
const HOST: &str = include_str!("opencode.mjs");
const MAX_PACKET: u64 = 1024 * 1024;
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(in crate::native) struct Grant {
    id: String,
    workspace: Option<PathBuf>,
    enabled: bool,
    current: Revision,
    previous: Option<Revision>,
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Revision {
    source: String,
    version: String,
    hash: String,
    entry: String,
    #[serde(default)]
    options: Value,
    // Display-only metadata from the isolated installation check. Execution
    // always uses a fresh registration from the approved snapshot.
    #[serde(default)]
    tools: Vec<(String, String)>,
}
fn approved(root: &Path, revision: &Revision) -> Result<PathBuf> {
    ensure!(
        revision.hash.len() == 64 && revision.hash.bytes().all(|c| c.is_ascii_hexdigit()),
        "Invalid revision"
    );
    let path = root.join("plugins").join(&revision.hash);
    checked_folder(&root.join("plugins"))?;
    checked_folder(&path)?;
    Ok(path)
}

struct Host {
    work: PathBuf,
    cancel: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<Result<()>>>,
    seq: u64,
    callback: u64,
    broken: bool,
    tools: Vec<(String, Tool)>,
}
fn send(work: &Path, name: &str, data: &Value) -> Result<()> {
    use std::io::Write;
    let bytes = serde_json::to_vec(data)?;
    ensure!(
        bytes.len() as u64 <= MAX_PACKET,
        "Plugin request exceeds 1 MiB"
    );
    let mut tmp = tempfile::NamedTempFile::new_in(work)?;
    tmp.write_all(&bytes)?;
    tmp.persist_noclobber(work.join(name))?;
    Ok(())
}
fn receive(path: &Path) -> Result<Option<Value>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file()
            && !crate::safe_files::is_link(&metadata)
            && metadata.len() <= MAX_PACKET,
        "Invalid plugin message"
    );
    let value = serde_json::from_reader(fs::File::open(path)?.take(MAX_PACKET))?;
    fs::remove_file(path)?;
    Ok(Some(value))
}
impl Host {
    fn start(dir: &Path, grant: &Grant, sid: u128, cancel: &AtomicBool) -> Result<Self> {
        let workspace = sandbox::Workspace::extension(HOST, "host.mjs", &BTreeMap::new())?;
        let work = workspace.staged_root();
        let hash = install::snapshot(dir, Some(&work.join("package")))?;
        ensure!(
            hash == grant.current.hash,
            "Plugin {} changed after approval",
            grant.id
        );
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = thread::spawn(move || {
            let mut command = Command::new("node");
            command.args([
                "--no-warnings",
                "--preserve-symlinks",
                "--preserve-symlinks-main",
                "--permission",
                "--allow-fs-read=.",
                "--allow-fs-write=.",
                "--max-old-space-size=192",
                "host.mjs",
            ]);
            let output = workspace.execute_extension(&command, 3600, &flag, b"")?;
            ensure!(
                output.success,
                "Node.js 24 host failed: {}",
                output.text.chars().take(500).collect::<String>()
            );
            Ok(())
        });
        let mut host = Self {
            work,
            cancel: stop,
            worker: Some(worker),
            seq: 0,
            callback: 0,
            broken: false,
            tools: vec![],
        };
        let result=host.rpc("setup",json!({"sessionID":sid.to_string(),"entry":grant.current.entry,"options":grant.current.options}),cancel,false)?;
        for spec in result.as_array().context("Missing plugin tools")? {
            let name = spec["name"].as_str().context("Missing tool name")?;
            let public = if name.starts_with("ctx_") {
                name.to_owned()
            } else {
                format!("ext_oc_{}_{name}", grant.id)
            };
            ensure!(
                tool_name(&public) && spec["schema"]["type"] == "object" && host.tools.len() < 32,
                "Unsupported plugin tool: {name}"
            );
            host.tools.push((
                name.into(),
                Tool {
                    name: public,
                    description: spec["description"]
                        .as_str()
                        .unwrap_or(name)
                        .chars()
                        .take(4096)
                        .collect(),
                    schema: spec["schema"].clone(),
                    native: None,
                },
            ));
        }
        Ok(host)
    }
    fn ended(&self) -> bool {
        self.broken
            || self
                .worker
                .as_ref()
                .is_none_or(thread::JoinHandle::is_finished)
    }
    fn rpc(
        &mut self,
        method: &str,
        params: Value,
        cancel: &AtomicBool,
        allowed: bool,
    ) -> Result<Value> {
        self.seq += 1;
        let id = self.seq;
        let deadline =
            Instant::now() + Duration::from_secs(if method == "shutdown" { 1 } else { 20 });
        self.broken = true;
        send(
            &self.work,
            &format!("request-{id}"),
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )?;
        let response = self.work.join(format!("response-{id}"));
        loop {
            if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
                let _ = send(&self.work, &format!("cancel-{id}"), &Value::Null);
                thread::sleep(Duration::from_millis(40));
                self.cancel.store(true, Ordering::Release);
                if cancel.load(Ordering::Acquire) {
                    return Err(Canceled.into());
                }
                bail!("Plugin timeout: {method}");
            }
            if let Some(res) = receive(&response)? {
                ensure!(
                    res["id"] == id && res["jsonrpc"] == "2.0",
                    "Invalid plugin response"
                );
                self.broken = false;
                if let Some(error) = res.get("error") {
                    bail!("{}", error["message"].as_str().unwrap_or("Plugin error"))
                }
                return Ok(res["result"].clone());
            }
            if self
                .worker
                .as_ref()
                .is_some_and(thread::JoinHandle::is_finished)
            {
                self.worker
                    .take()
                    .unwrap()
                    .join()
                    .map_err(|_| anyhow::anyhow!("Plugin worker crashed"))??;
                bail!("Plugin host exited during {method}")
            }
            let next = self.callback + 1;
            if let Some(req) = receive(&self.work.join(format!("callback-{next}")))? {
                ensure!(
                    req["id"] == next
                        && req["jsonrpc"] == "2.0"
                        && req["method"] == "permission.assert",
                    "Invalid plugin callback"
                );
                self.callback = next;
                // The user approved only this invocation in the isolated workspace.
                let action = req["params"]["action"].as_str().unwrap_or_default();
                let ok = allowed
                    && method == "execute"
                    && self
                        .tools
                        .iter()
                        .any(|(name, _)| name == action && params["name"] == *name);
                send(
                    &self.work,
                    &format!("decision-{next}"),
                    &json!({"jsonrpc":"2.0","id":next,"result":ok}),
                )?;
            }
            thread::sleep(Duration::from_millis(12));
        }
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        if !self.ended() {
            let _ = self.rpc("shutdown", Value::Null, &AtomicBool::new(false), false);
        }
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Default)]
pub(in crate::native) struct Session {
    hosts: BTreeMap<String, (Grant, Host)>,
    pub(in crate::native) active: bool,
}
fn selected<'a>(grants: &'a [Grant], workspace: &Path) -> Vec<&'a Grant> {
    let mut ids = BTreeSet::new();
    grants
        .iter()
        .filter(|g| g.workspace.as_deref() == Some(workspace))
        .chain(grants.iter().filter(|g| g.workspace.is_none()))
        .filter(|g| ids.insert(&g.id) && g.enabled)
        .collect()
}
pub(in crate::native) fn tool_summaries<'a>(
    grants: &'a [Grant],
    workspace: &Path,
) -> impl Iterator<Item = &'a (String, String)> {
    selected(grants, workspace)
        .into_iter()
        .flat_map(|g| &g.current.tools)
}

impl Session {
    pub(in crate::native) fn retain_approved(&mut self, grants: &[Grant], workspace: &Path) {
        let scoped = selected(grants, workspace);
        self.hosts
            .retain(|_, (g, h)| scoped.contains(&&*g) && !h.ended());
        self.active &= !self.hosts.is_empty();
    }

    pub(in crate::native) fn prepare(
        &mut self,
        root: &Path,
        workspace: &Path,
        grants: &[Grant],
        sid: u128,
        screen: &mut Screen,
    ) -> Result<Vec<Tool>> {
        self.retain_approved(grants, workspace);
        for g in selected(grants, workspace) {
            if !self.hosts.contains_key(&g.id) {
                let dir = approved(root, &g.current)?;
                let cancel = AtomicBool::new(false);
                let host = thread::scope(|s| {
                    let worker = s.spawn(|| Host::start(&dir, g, sid, &cancel));
                    screen.wait_for_tool(&g.id, &cancel, worker)
                })??;
                self.hosts.insert(g.id.clone(), (g.clone(), host));
            }
        }
        let mut names = BTreeSet::new();
        let mut tools = vec![];
        for (_, host) in self.hosts.values() {
            for (_, t) in &host.tools {
                ensure!(names.insert(&t.name), "Duplicate plugin tool: {}", t.name);
                tools.push(t.clone());
            }
        }
        self.active = !self.hosts.is_empty();
        Ok(tools)
    }
    pub(in crate::native) fn hook(&mut self, method: &str, params: Value) -> Result<String> {
        let mut output = String::new();
        if self.active {
            for (_, host) in self.hosts.values_mut() {
                let result = host.rpc(method, params.clone(), &AtomicBool::new(false), false)?;
                if let Some(text) = result.as_str() {
                    output.push('\n');
                    output.push_str(text);
                }
            }
        }
        Ok(output)
    }
    pub(in crate::native) fn intercept(
        &mut self,
        action: &mut Value,
        id: &str,
        output: Option<(&str, bool)>,
    ) -> Result<String> {
        let mut content = output.map_or("", |x| x.0).to_owned();
        if !self.active || self.hosts.is_empty() {
            return Ok(content);
        }
        let name = action["action"].as_str().unwrap_or_default().to_owned();
        for (_, host) in self.hosts.values_mut() {
            let plugin = host.tools.iter().find(|(_, t)| t.name == name);
            let tool = plugin.map_or(name.as_str(), |(raw, _)| raw);
            let input = if tool_name(&name) {
                action["input"].clone()
            } else {
                let mut args = action.clone();
                args.as_object_mut()
                    .context("Invalid action")?
                    .remove("action");
                args
            };
            let params = json!({"tool":tool,"input":input,"id":id,"output":content,"failed":output.is_some_and(|x|x.1)});
            if output.is_some() {
                let reply = host.rpc("after", params, &AtomicBool::new(false), false)?;
                if let Some(text) = reply.as_str() {
                    content = text.into();
                }
            } else {
                let mut args = host.rpc("before", params, &AtomicBool::new(false), false)?;
                ensure!(args.is_object(), "Plugin returned invalid arguments");
                if tool_name(&name) {
                    action["input"] = args;
                } else {
                    args["action"] = json!(name);
                    *action = args;
                }
            }
        }
        Ok(content)
    }
    pub(in crate::native) fn call(
        &mut self,
        screen: &mut Screen,
        name: &str,
        input: &Value,
    ) -> Result<String> {
        let (host, raw) = self
            .hosts
            .values_mut()
            .find_map(|(_, h)| {
                let raw = h.tools.iter().find(|(_, t)| t.name == name)?.0.clone();
                Some((h, raw))
            })
            .context("Plugin unavailable")?;
        ensure!(
            self.active
                && screen.review(
                    tr!(
                        "Вызвать инструмент плагина в изоляции?",
                        "Run isolated plugin tool?"
                    ),
                    &format!("{name}\n{input}")
                )?,
            "{}",
            tr!("Вызов отклонён.", "Call declined.")
        );
        let cancel = AtomicBool::new(false);
        let value = thread::scope(|s| {
            let worker =
                s.spawn(|| host.rpc("execute", json!({"name":raw,"input":input}), &cancel, true));
            screen.wait_for_tool(name, &cancel, worker)
        })??;
        Ok(value.as_str().unwrap_or_default().into())
    }
}

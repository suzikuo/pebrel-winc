//! Official-skill delivery into running WSL distributions.
//!
//! Two phases, mirroring the hook installer: a startup pass that only touches
//! distributions already running (never cold-starts one, R4), and a per-tab
//! notification that syncs the distribution the user actually opened. Both run
//! on background workers; the UI thread only ever does a `try_send`.
//!
//! Transport: `\\wsl.localhost\…` 9P first, because it reuses
//! [`super::ensure_official_skills`] (atomic writes, `.bak-<secs>` protection),
//! then `wsl.exe --exec node -` with a stdin script when 9P is unreachable.
//! The guest scripts mirror `sync_one()` exactly: version gate, per-file hash
//! comparison, backup, trusted fixed-path retirement, temp-file rename, and
//! `.pebrel-managed` rewrite.
//!
//! Only `~/.agents/skills/{pebrel-runtime,pebrel-multi-agent}` is written; no
//! optional CLI roots are created implicitly.

#![cfg_attr(not(windows), allow(dead_code))]

use std::time::Duration;

use super::SyncReport;

const RETRY_AFTER: Duration = Duration::from_secs(300);
const HOME_BUDGET: Duration = Duration::from_secs(2);
const TASK_BUDGET: Duration = Duration::from_secs(5);
const MAX_OUTPUT: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WslSkillTarget {
    pub distro: String,
    pub user: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WslSyncTransport {
    Unc9p,
    WslExec,
}

#[derive(Clone, Debug)]
pub(crate) struct WslDistroSyncReport {
    pub distro: String,
    pub transport: Option<WslSyncTransport>,
    pub report: Result<SyncReport, String>,
}

/// Parse `wsl.exe -l -q --running`: UTF-16LE (with or without BOM) or UTF-8.
/// Empty lines and Docker's plumbing distributions are dropped.
pub(crate) fn decode_wsl_list_output(raw: &[u8]) -> Vec<String> {
    let text = if raw.starts_with(&[0xff, 0xfe]) {
        decode_utf16le(&raw[2..])
    } else if raw.starts_with(&[0xef, 0xbb, 0xbf]) {
        String::from_utf8_lossy(&raw[3..]).into_owned()
    } else if looks_utf16le(raw) {
        decode_utf16le(raw)
    } else {
        String::from_utf8_lossy(raw).into_owned()
    };
    text.split('\n')
        .map(|line| line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}' || c == '\0'))
        .filter(|name| !name.is_empty() && !name.starts_with("docker-desktop"))
        .map(str::to_owned)
        .collect()
}

fn looks_utf16le(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    let zeros = bytes.chunks_exact(2).filter(|pair| pair[1] == 0).count();
    zeros * 3 >= bytes.len() / 2
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> =
        bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    String::from_utf16_lossy(&units)
}

/// `guest_home` must be an absolute POSIX home, never a traversal or a
/// control-character carrier: it is spliced into every later target path.
fn valid_guest_home(home: &str) -> bool {
    home.starts_with('/')
        && !home.contains('\0')
        && !home.chars().any(char::is_control)
        && !home.split('/').any(|part| part == "..")
}

fn parse_guest_report(raw: &[u8]) -> Result<SyncReport, String> {
    let text = String::from_utf8_lossy(raw);
    let line = text
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("PEBREL_SKILL_SYNC="))
        .ok_or("guest sync produced no report")?;
    let value: serde_json::Value =
        serde_json::from_str(line).map_err(|error| format!("invalid guest report: {error}"))?;
    if let Some(error) = value.get("error").and_then(serde_json::Value::as_str) {
        return Err(format!("guest sync failed: {error}"));
    }
    let strings = |key: &str| -> Vec<String> {
        value
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items.iter().filter_map(serde_json::Value::as_str).map(str::to_owned).collect()
            })
            .unwrap_or_default()
    };
    Ok(SyncReport {
        installed: strings("installed"),
        updated: strings("updated"),
        up_to_date: strings("up_to_date"),
        backups: strings("backups").into_iter().map(std::path::PathBuf::from).collect(),
        warnings: strings("warnings"),
    })
}

fn log_report_warnings(context: &str, report: &SyncReport) {
    for warning in &report.warnings {
        log::warn!("official skills: {context}: {warning}");
    }
}

#[cfg(windows)]
mod platform {
    use std::collections::{BTreeMap, HashMap};
    use std::process::Command;
    use std::sync::{Mutex, OnceLock, mpsc};
    use std::time::{Duration, Instant};

    use base64::Engine as _;
    use serde_json::json;

    use super::*;

    pub(crate) fn spawn_startup_official_sync() {
        let spawned =
            std::thread::Builder::new().name("pebrel-wsl-skills-start".into()).spawn(|| {
                // Let the first frame win; startup sync is never urgent.
                std::thread::sleep(Duration::from_millis(800));
                if let Some(home) = crate::platform::dirs::home_dir() {
                    let root = super::super::default_skill_roots(&home).primary;
                    match super::super::ensure_official_skills(&root, false) {
                        Ok(report) => log_report_warnings("host", &report),
                        Err(error) => log::warn!("official skills: host sync failed: {error}"),
                    }
                }
                for distro in running_distros() {
                    let target = WslSkillTarget { distro, user: None };
                    let outcome = sync_official_to_wsl(&target, false);
                    match outcome.report {
                        Ok(report) => {
                            log_report_warnings(&outcome.distro, &report);
                            log::debug!(
                                "official skills: synced {} via {:?}",
                                outcome.distro,
                                outcome.transport
                            );
                        },
                        Err(error) => log::warn!(
                            "official skills: WSL sync failed for {}: {error}",
                            outcome.distro
                        ),
                    }
                }
            });
        if let Err(error) = spawned {
            log::warn!("official skills: could not start background sync: {error}");
        }
    }

    /// Only Running distributions: a stopped distro would be cold-started by
    /// `wsl.exe -l`/9P and must wait for its own first tab (R4).
    pub(crate) fn running_distros() -> Vec<String> {
        let mut command = Command::new("wsl.exe");
        command.args(["--list", "--quiet", "--running"]);
        crate::platform::process::hidden_command(&mut command);
        let output = crate::platform::process_output::read_with_input(
            command,
            &[],
            Duration::from_secs(2),
            256 * 1024,
            &|| false,
        );
        match output {
            Ok(raw) => decode_wsl_list_output(&raw),
            Err(error) => {
                log::warn!("official skills: could not list running WSL distributions: {error}");
                Vec::new()
            },
        }
    }

    pub(crate) fn notify_wsl_tab_opened(distro: String, user: Option<String>) {
        if distro.trim().is_empty() {
            return;
        }
        let target = WslSkillTarget { distro, user };
        match worker().and_then(|sender| sender.try_send(target).ok()) {
            Some(()) => {},
            None => log::warn!("official skills: WSL sync queue unavailable"),
        }
    }

    fn worker() -> Option<&'static mpsc::SyncSender<WslSkillTarget>> {
        static WORKER: OnceLock<Option<mpsc::SyncSender<WslSkillTarget>>> = OnceLock::new();
        WORKER
            .get_or_init(|| {
                let (sender, receiver) = mpsc::sync_channel::<WslSkillTarget>(16);
                std::thread::Builder::new()
                    .name("pebrel-wsl-skills".into())
                    .spawn(move || {
                        let mut attempted: HashMap<WslSkillTarget, Instant> = HashMap::new();
                        while let Ok(target) = receiver.recv() {
                            attempted.retain(|_, at| at.elapsed() < RETRY_AFTER);
                            if attempted.contains_key(&target) {
                                continue;
                            }
                            // Bounded even when custom launchers invent users.
                            if attempted.len() >= 32 {
                                attempted.clear();
                            }
                            attempted.insert(target.clone(), Instant::now());
                            let outcome = sync_official_to_wsl(&target, false);
                            match outcome.report {
                                Ok(report) => {
                                    log_report_warnings(&outcome.distro, &report);
                                    log::debug!(
                                        "official skills: synced {} via {:?}",
                                        outcome.distro,
                                        outcome.transport
                                    );
                                },
                                Err(error) => log::warn!(
                                    "official skills: WSL sync failed for {}: {error}",
                                    outcome.distro
                                ),
                            }
                        }
                    })
                    .ok()
                    .map(|_| sender)
            })
            .as_ref()
    }

    pub(crate) fn sync_official_to_wsl(
        target: &WslSkillTarget,
        force: bool,
    ) -> WslDistroSyncReport {
        let deadline = Instant::now() + TASK_BUDGET;
        let home = match guest_home(target) {
            Ok(home) => home,
            Err(error) => {
                return WslDistroSyncReport {
                    distro: target.distro.clone(),
                    transport: None,
                    report: Err(error),
                };
            },
        };
        let guest_skills = format!("{home}/.agents/skills");
        let unc_root = crate::shell_detect::wsl_unc_path(&target.distro, &guest_skills);
        let probe = crate::shell_detect::wsl_unc_path(&target.distro, "/etc");

        if probe.is_dir() {
            let mut outcome = super::super::ensure_official_skills(&unc_root, force);
            if outcome.as_ref().is_err_and(|error| retryable_9p(&error.to_string())) {
                std::thread::sleep(Duration::from_millis(50));
                outcome = super::super::ensure_official_skills(&unc_root, force);
            }
            if let Ok(report) = outcome {
                return WslDistroSyncReport {
                    distro: target.distro.clone(),
                    transport: Some(WslSyncTransport::Unc9p),
                    report: Ok(report),
                };
            }
            log::warn!("official skills: 9P write failed for {}; using wsl.exe", target.distro);
        }

        let report = run_guest_sync(target, force, deadline);
        WslDistroSyncReport {
            distro: target.distro.clone(),
            transport: Some(WslSyncTransport::WslExec),
            report,
        }
    }

    fn retryable_9p(message: &str) -> bool {
        message.contains("PermissionDenied")
            || message.contains("os error 5")
            || message.contains("os error 32")
            || message.contains("EBUSY")
    }

    fn guest_home(target: &WslSkillTarget) -> Result<String, String> {
        static HOMES: OnceLock<Mutex<HashMap<WslSkillTarget, String>>> = OnceLock::new();
        let cache = HOMES.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(home) = cache.lock().ok().and_then(|map| map.get(target).cloned()) {
            return Ok(home);
        }
        let mut command = guest_command(target);
        command.arg("sh").arg("-c").arg("printf %s \"$HOME\"");
        let raw = crate::platform::process_output::read_with_input(
            command,
            &[],
            HOME_BUDGET,
            4096,
            &|| false,
        )
        .map_err(|error| format!("$HOME probe failed for {}: {error}", target.distro))?;
        let home = String::from_utf8_lossy(&raw).trim().to_owned();
        if !valid_guest_home(&home) {
            return Err(format!("guest $HOME is not an absolute home: {home:?}"));
        }
        if let Ok(mut map) = cache.lock() {
            map.insert(target.clone(), home.clone());
        }
        Ok(home)
    }

    fn guest_command(target: &WslSkillTarget) -> Command {
        let mut command =
            crate::shell_detect::wsl_exec_command(&target.distro, target.user.as_deref());
        crate::platform::process::hidden_command(&mut command);
        command
    }

    fn run_guest_sync(
        target: &WslSkillTarget,
        force: bool,
        deadline: Instant,
    ) -> Result<SyncReport, String> {
        let payload = payload(force)?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&payload);
        let remaining = deadline.saturating_duration_since(Instant::now());
        let budget = if remaining < Duration::from_millis(500) {
            Duration::from_millis(500)
        } else {
            remaining
        };
        let node = GUEST_JS.replace("__PAYLOAD__", &encoded);
        let mut command = guest_command(target);
        command.arg("node").arg("-");
        match crate::platform::process_output::read_with_input(
            command,
            node.as_bytes(),
            budget,
            MAX_OUTPUT,
            &|| false,
        ) {
            Ok(raw) => parse_guest_report(&raw),
            Err(node_error) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining < Duration::from_millis(500) {
                    return Err(format!(
                        "guest node sync failed ({node_error}) and the 5s budget is spent"
                    ));
                }
                let python = GUEST_PY.replace("__PAYLOAD__", &encoded);
                let mut command = guest_command(target);
                command.arg("python3").arg("-");
                let raw = crate::platform::process_output::read_with_input(
                    command,
                    python.as_bytes(),
                    remaining,
                    MAX_OUTPUT,
                    &|| false,
                )
                .map_err(|python_error| {
                    format!("guest sync unavailable: node ({node_error}); python3 ({python_error})")
                })?;
                parse_guest_report(&raw)
            },
        }
    }

    pub(super) fn payload(force: bool) -> Result<Vec<u8>, String> {
        let manifest: serde_json::Value =
            serde_json::from_str(super::super::official::MANIFEST_JSON)
                .map_err(|error| format!("embedded manifest: {error}"))?;
        let mut files: BTreeMap<&str, BTreeMap<&str, String>> = BTreeMap::new();
        for (skill, relative, bytes) in super::super::official::EMBEDDED {
            files
                .entry(*skill)
                .or_default()
                .insert(*relative, base64::engine::general_purpose::STANDARD.encode(bytes));
        }
        let retired_manifests = super::super::official::RETIRED_MANIFESTS
            .iter()
            .map(|source| {
                let files = source
                    .files
                    .iter()
                    .map(|file| (file.path, file.sha256))
                    .collect::<BTreeMap<_, _>>();
                json!({ "version": source.version, "files": files })
            })
            .collect::<Vec<_>>();
        serde_json::to_vec(&json!({
            "force": force,
            "manifest": manifest,
            "skills": files,
            "retired_paths": super::super::official::RETIRED_PATHS,
            "retired_manifests": retired_manifests,
        }))
        .map_err(|error| format!("embedded skill payload: {error}"))
    }

    const GUEST_JS: &str = r#"const fs=require("fs"),path=require("path"),crypto=require("crypto");
const P=JSON.parse(Buffer.from("__PAYLOAD__","base64").toString("utf8"));
const sha=b=>crypto.createHash("sha256").update(b).digest("hex");
const ver=v=>{if(typeof v!=="string")return null;const p=v.trim().replace(/^v/,"").split(".");if(p.length!==3)return null;const n=p.map(Number);return n.every(Number.isFinite)?n:null;};
const newer=(a,b)=>{const c=ver(a);if(!c)return false;const i=ver(b);if(!i)return true;for(let k=0;k<3;k++)if(c[k]!==i[k])return c[k]>i[k];return false;};
const guestHome=process.env.HOME;
if(!guestHome||guestHome[0]!=="/"){process.stdout.write("PEBREL_SKILL_SYNC="+JSON.stringify({error:"HOME is not absolute"})+"\n");process.exit(0);}
const home=path.resolve(guestHome);
const report={installed:[],updated:[],up_to_date:[],backups:[],warnings:[]};
const root=path.join(home,".agents","skills");
const linkedPath=file=>{
  for(let current=file;current!==home;current=path.dirname(current)){
    try { if(fs.lstatSync(current).isSymbolicLink()) return current; }
    catch(error) { if(error.code!=="ENOENT") throw error; }
  }
  return null;
};
const rejectLinks=file=>{
  const linked=linkedPath(file);
  if(linked){process.stdout.write("PEBREL_SKILL_SYNC="+JSON.stringify({error:"linked skill path: "+linked})+"\n");process.exit(0);}
};
const atomic=(file,data)=>{fs.mkdirSync(path.dirname(file),{recursive:true});const tmp=path.join(path.dirname(file),"."+path.basename(file)+".pebrel-tmp-"+process.pid+"-"+Math.random().toString(36).slice(2));fs.writeFileSync(tmp,data);fs.renameSync(tmp,file);};
for(const skill of P.manifest.skills){
  const name=skill.name,target=path.join(root,name);
  rejectLinks(path.join(target,".pebrel-managed"));
  let marker=null;try{marker=JSON.parse(fs.readFileSync(path.join(target,".pebrel-managed"),"utf8"));}catch{}
  const oldMarkerFiles=marker&&marker.files&&typeof marker.files==="object"?marker.files:{};
  const exists=fs.existsSync(target);
  if(!P.force&&exists&&!newer(skill.version,marker&&marker.version?marker.version:"")){report.up_to_date.push(name);continue;}
  const files=P.skills[name]||{},markerFiles={};
  for(const rel of Object.keys(files)){
    if(rel.startsWith("/")||rel.includes("\\")||rel.includes(":")||rel.split("/").some(p=>!p||p==="."||p===".."))throw new Error("unsafe path "+rel);
    const abs=path.join(target,rel),data=Buffer.from(files[rel],"base64");
    rejectLinks(abs);
    if(fs.existsSync(abs)){
      const previous=fs.readFileSync(abs),current=sha(previous);
      if(oldMarkerFiles[rel]!==current&&!previous.equals(data)){
        const stamp=Math.floor(Date.now()/1000);let backup=abs+".bak-"+stamp,n=0;
        for (;;) {
          try { fs.copyFileSync(abs,backup,fs.constants.COPYFILE_EXCL); break; }
          catch(error) { if(error.code!=="EEXIST") throw error; }
          n++;backup=abs+".bak-"+stamp+"-"+n;
        }
        report.backups.push(backup);
      }
    }
    atomic(abs,data);markerFiles[rel]=sha(data);
  }
  if(name==="pebrel-multi-agent"){
    const warn=message=>report.warnings.push(name+": "+message);
    for(const rel of Object.keys(oldMarkerFiles)){
      if(!Object.prototype.hasOwnProperty.call(files,rel)&&!P.retired_paths.includes(rel))
        warn("preserved unrecognized old marker path "+JSON.stringify(rel)+"; it is outside the retired-path allowlist");
    }
    for(const rel of P.retired_paths){
      if(Object.prototype.hasOwnProperty.call(files,rel))continue;
      if(rel.startsWith("/")||rel.includes("\\")||rel.includes(":")||rel.split("/").some(p=>!p||p==="."||p===".."))throw new Error("unsafe retired path "+rel);
      const abs=path.join(target,...rel.split("/"));
      const linked=linkedPath(abs);
      if(linked){warn("preserved retired path "+rel+": linked path "+linked);continue;}
      let st;try{st=fs.lstatSync(abs);}catch(error){if(error.code==="ENOENT")continue;throw error;}
      if(!st.isFile()){warn("preserved non-regular retired path "+rel);continue;}
      if(!marker){warn("preserved untracked retired path "+rel+"; no official marker is available");continue;}
      const tracked=oldMarkerFiles[rel];
      if(typeof tracked!=="string"){warn("preserved untracked retired path "+rel);continue;}
      const source=(P.retired_manifests||[]).find(item=>item.version===marker.version);
      if(!source){warn("preserved retired path "+rel+"; marker version has no trusted history");continue;}
      const trusted=source.files&&source.files[rel];
      if(typeof trusted!=="string"){warn("preserved retired path "+rel+"; no historical hash is recorded for marker version "+marker.version);continue;}
      const current=sha(fs.readFileSync(abs));
      if(current!==tracked){warn("preserved modified retired path "+rel+"; its contents differ from the marker");continue;}
      if(current!==trusted){warn("preserved retired path "+rel+"; its hash is not trusted for marker version "+marker.version);continue;}
      const finalLink=linkedPath(abs);
      if(finalLink){warn("preserved retired path "+rel+": linked path "+finalLink);continue;}
      let finalStat;try{finalStat=fs.lstatSync(abs);}catch(error){if(error.code==="ENOENT")continue;throw error;}
      if(!finalStat.isFile()){warn("preserved non-regular retired path "+rel);continue;}
      fs.unlinkSync(abs);
    }
  }
  atomic(path.join(target,".pebrel-managed"),JSON.stringify({version:skill.version,files:markerFiles},null,2)+"\n");
  (exists?report.updated:report.installed).push(name);
}
process.stdout.write("PEBREL_SKILL_SYNC="+JSON.stringify(report)+"\n");
"#;

    const GUEST_PY: &str = r#"import base64, hashlib, json, os, stat, sys, time
P = json.loads(base64.b64decode("__PAYLOAD__").decode("utf-8"))
def ver(v):
    if not isinstance(v, str): return None
    p = v.strip().lstrip("v").split(".")
    if len(p) != 3: return None
    try: return tuple(int(x) for x in p)
    except ValueError: return None
def newer(a, b):
    c = ver(a)
    if not c: return False
    i = ver(b)
    if not i: return True
    return c > i
def atomic(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = os.path.join(os.path.dirname(path), "." + os.path.basename(path) + ".pebrel-tmp-%d-%d" % (os.getpid(), id(data)))
    with open(tmp, "wb") as f: f.write(data)
    os.replace(tmp, path)
def report_error(message):
    sys.stdout.write("PEBREL_SKILL_SYNC=" + json.dumps({"error": message}) + "\n")
    sys.exit(0)
home = os.environ.get("HOME", "")
if not home.startswith("/"): report_error("HOME is not absolute")
home = os.path.normpath(home)
root = os.path.join(home, ".agents", "skills")
def linked_path(path):
    while path != home:
        try:
            if os.path.islink(path): return path
        except OSError:
            pass
        path = os.path.dirname(path)
    return None
def reject_links(path):
    linked = linked_path(path)
    if linked: report_error("linked skill path: " + linked)
report = {"installed": [], "updated": [], "up_to_date": [], "backups": [], "warnings": []}
for skill in P["manifest"]["skills"]:
    name = skill["name"]; target = os.path.join(root, name)
    reject_links(os.path.join(target, ".pebrel-managed"))
    marker = None
    try:
        with open(os.path.join(target, ".pebrel-managed"), "r", encoding="utf-8") as f: marker = json.load(f)
    except Exception: marker = None
    old_marker_files = marker.get("files") if isinstance(marker, dict) and isinstance(marker.get("files"), dict) else {}
    exists = os.path.isdir(target)
    if not P["force"] and exists and not newer(skill["version"], marker.get("version", "") if isinstance(marker, dict) else ""):
        report["up_to_date"].append(name); continue
    files = P["skills"].get(name, {}); marker_files = {}
    for rel, encoded in files.items():
        parts = rel.split("/")
        if rel.startswith("/") or "\\" in rel or ":" in rel or any(p in ("", ".", "..") for p in parts):
            raise SystemExit("unsafe path " + rel)
        abs_path = os.path.join(target, *parts); data = base64.b64decode(encoded)
        reject_links(abs_path)
        if os.path.isfile(abs_path):
            with open(abs_path, "rb") as f: previous = f.read()
            current = hashlib.sha256(previous).hexdigest()
            if old_marker_files.get(rel) != current and previous != data:
                stamp = int(time.time()); backup = abs_path + ".bak-" + str(stamp); n = 0
                while True:
                    try:
                        with open(abs_path, "rb") as src, open(backup, "xb") as dst: dst.write(src.read())
                        break
                    except FileExistsError:
                        n += 1; backup = abs_path + ".bak-" + str(stamp) + "-" + str(n)
                report["backups"].append(backup)
        atomic(abs_path, data); marker_files[rel] = hashlib.sha256(data).hexdigest()
    if name == "pebrel-multi-agent":
        def warn(message): report["warnings"].append(name + ": " + message)
        for rel in old_marker_files:
            if rel not in files and rel not in P["retired_paths"]:
                warn("preserved unrecognized old marker path %r; it is outside the retired-path allowlist" % rel)
        for rel in P["retired_paths"]:
            if rel in files: continue
            parts = rel.split("/")
            if rel.startswith("/") or "\\" in rel or ":" in rel or any(p in ("", ".", "..") for p in parts):
                raise SystemExit("unsafe retired path " + rel)
            abs_path = os.path.join(target, *parts)
            linked = linked_path(abs_path)
            if linked:
                warn("preserved retired path " + rel + ": linked path " + linked); continue
            try: current_stat = os.lstat(abs_path)
            except FileNotFoundError: continue
            if not stat.S_ISREG(current_stat.st_mode):
                warn("preserved non-regular retired path " + rel); continue
            if not isinstance(marker, dict):
                warn("preserved untracked retired path " + rel + "; no official marker is available"); continue
            tracked = old_marker_files.get(rel)
            if not isinstance(tracked, str):
                warn("preserved untracked retired path " + rel); continue
            source = next((item for item in P.get("retired_manifests", []) if item.get("version") == marker.get("version")), None)
            if source is None:
                warn("preserved retired path " + rel + "; marker version has no trusted history"); continue
            trusted = (source.get("files") or {}).get(rel)
            if not isinstance(trusted, str):
                warn("preserved retired path " + rel + "; no historical hash is recorded for marker version " + str(marker.get("version"))); continue
            with open(abs_path, "rb") as f: current = hashlib.sha256(f.read()).hexdigest()
            if current != tracked:
                warn("preserved modified retired path " + rel + "; its contents differ from the marker"); continue
            if current != trusted:
                warn("preserved retired path " + rel + "; its hash is not trusted for marker version " + str(marker.get("version"))); continue
            linked = linked_path(abs_path)
            if linked:
                warn("preserved retired path " + rel + ": linked path " + linked); continue
            try: final_stat = os.lstat(abs_path)
            except FileNotFoundError: continue
            if not stat.S_ISREG(final_stat.st_mode):
                warn("preserved non-regular retired path " + rel); continue
            os.unlink(abs_path)
    atomic(os.path.join(target, ".pebrel-managed"), (json.dumps({"version": skill["version"], "files": marker_files}, indent=2) + "\n").encode("utf-8"))
    (report["updated"] if exists else report["installed"]).append(name)
sys.stdout.write("PEBREL_SKILL_SYNC=" + json.dumps(report) + "\n")
"#;
}

#[cfg(windows)]
pub(crate) use platform::{notify_wsl_tab_opened, spawn_startup_official_sync};

#[cfg(not(windows))]
pub(crate) fn spawn_startup_official_sync() {}

#[cfg(not(windows))]
pub(crate) fn notify_wsl_tab_opened(_distro: String, _user: Option<String>) {}

#[cfg(not(windows))]
pub(crate) fn sync_official_to_wsl(target: &WslSkillTarget, _force: bool) -> WslDistroSyncReport {
    WslDistroSyncReport {
        distro: target.distro.clone(),
        transport: None,
        report: Err("WSL skill sync is only available on Windows".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16le(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn decodes_utf16le_with_and_without_bom_and_filters_docker() {
        let plain = utf16le("Ubuntu-24.04\r\nDebian\r\n\r\n");
        assert_eq!(decode_wsl_list_output(&plain), ["Ubuntu-24.04", "Debian"]);

        let mut bom = vec![0xff, 0xfe];
        bom.extend(utf16le("Ubuntu\r\n"));
        assert_eq!(decode_wsl_list_output(&bom), ["Ubuntu"]);

        let mut docker = utf16le("Ubuntu\r\ndocker-desktop-data\r\ndocker-desktop\r\n");
        docker.extend([0x00, 0x00]);
        assert_eq!(decode_wsl_list_output(&docker), ["Ubuntu"]);
    }

    #[test]
    fn decodes_utf8_and_drops_blank_lines() {
        assert_eq!(
            decode_wsl_list_output(b"Ubuntu-24.04\n\n  Debian  \n"),
            ["Ubuntu-24.04", "Debian"]
        );
        assert!(decode_wsl_list_output(b"").is_empty());
    }

    #[test]
    fn guest_home_validation_rejects_traversal_and_relative_paths() {
        assert!(valid_guest_home("/home/alice"));
        assert!(valid_guest_home("/root"));
        assert!(!valid_guest_home("home/alice"));
        assert!(!valid_guest_home("/home/../etc"));
        assert!(!valid_guest_home("/home/a\nb"));
        assert!(!valid_guest_home("/home/a\0"));
        assert!(!valid_guest_home(""));
    }

    #[test]
    fn guest_report_round_trips() {
        let raw = b"noise\nPEBREL_SKILL_SYNC={\"installed\":[\"pebrel-runtime\"],\"updated\":[],\"up_to_date\":[\"pebrel-multi-agent\"],\"backups\":[\"/home/a/.agents/skills/x/SKILL.md.bak-1\"],\"warnings\":[\"preserved retired file\"]}\n";
        let report = parse_guest_report(raw).expect("report");
        assert_eq!(report.installed, ["pebrel-runtime"]);
        assert_eq!(report.up_to_date, ["pebrel-multi-agent"]);
        assert_eq!(report.backups.len(), 1);
        assert_eq!(report.warnings, ["preserved retired file"]);
        assert!(parse_guest_report(b"nothing").is_err());
        assert!(parse_guest_report(br#"PEBREL_SKILL_SYNC={"error":"node missing"}"#).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn guest_payload_includes_retired_paths_and_historical_manifests() {
        let raw = platform::payload(false).expect("payload");
        let parsed: serde_json::Value = serde_json::from_slice(&raw).expect("payload json");
        let retired_paths = parsed["retired_paths"].as_array().expect("retired_paths");
        assert_eq!(retired_paths.len(), 7);
        assert!(retired_paths.iter().any(|item| item == "scripts/coord-wait.mjs"));
        let manifests = parsed["retired_manifests"].as_array().expect("retired_manifests");
        assert_eq!(manifests.len(), 2);
        assert_eq!(manifests[0]["version"], "2.8.9");
        assert_eq!(manifests[1]["version"], "2.8.10");
        assert_eq!(
            manifests[1]["files"]["scripts/coord-wait.mjs"],
            "07b16e59d9c7ba2b6044fc69ed733631728c9cc63c4c151802cb89040751aacf"
        );
    }
}

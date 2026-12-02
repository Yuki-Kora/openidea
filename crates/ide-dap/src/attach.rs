//! Attach to Process: the current user's processes, grouped by the debugger that can
//! attach to them (IDEA's `XAttachDebuggerProvider`s): JVMs with a JDWP agent, Node,
//! Python (debugpy injection), .NET (netcoredbg), Go binaries (Delve) and anything else
//! natively (LLDB).

use crate::adapter;
use ide_core::{IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::Path;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::list_processes;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AttachKind {
    Unity,
    Java,
    Node,
    Python,
    Dotnet,
    Go,
    Native,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AttachableProcess {
    pub pid: u32,
    /// Executable name.
    pub name: String,
    pub command_line: String,
    pub kind: AttachKind,
    /// Debug adapter that attaches to it.
    pub adapter: String,
    /// Debug port the process listens on (JDWP, `--inspect`, `debugpy --listen`).
    pub host: Option<String>,
    pub port: Option<u16>,
}

/// One row of the process table.
#[derive(Clone, Debug)]
pub struct RawProcess {
    pub pid: u32,
    pub exe: String,
    pub args: String,
}

/// `[host:]port` of a debug agent address (`*` and empty hosts mean loopback).
fn host_port(addr: &str) -> Option<(Option<String>, u16)> {
    let addr = addr.trim();
    let (host, port) = match addr.rsplit_once(':') {
        Some((h, p)) => (Some(h), p),
        None => (None, addr),
    };
    let port: u16 = port.parse().ok()?;
    let host = host.filter(|h| !h.is_empty() && *h != "*" && *h != "0.0.0.0").map(str::to_owned);
    Some((host, port))
}

/// `-agentlib:jdwp=transport=dt_socket,server=y,address=*:5005` (or `-Xrunjdwp:`).
pub fn jdwp_address(args: &str) -> Option<(Option<String>, u16)> {
    let opts = args
        .split_whitespace()
        .map(|arg| arg.trim_matches('"'))
        .find_map(|a| a.strip_prefix("-agentlib:jdwp=").or_else(|| a.strip_prefix("-Xrunjdwp:")))?;
    let mut server = false;
    let mut address = None;
    for kv in opts.split(',') {
        match kv.split_once('=') {
            Some(("server", v)) => server = v == "y",
            Some(("address", v)) => address = Some(v),
            _ => {}
        }
    }
    if !server {
        return None;
    }
    host_port(address?)
}

/// `--inspect`, `--inspect-brk=9230`, `--inspect=127.0.0.1:9230` (default port 9229).
fn inspect_address(args: &str) -> Option<(Option<String>, u16)> {
    args.split_whitespace().map(|arg| arg.trim_matches('"')).find_map(|a| {
        let rest = a.strip_prefix("--inspect-brk").or_else(|| a.strip_prefix("--inspect"))?;
        if rest.is_empty() { Some((None, 9229)) } else { host_port(rest.strip_prefix('=')?) }
    })
}

/// `-m debugpy --listen [host:]port`.
fn debugpy_listen(args: &str) -> Option<(Option<String>, u16)> {
    let words: Vec<&str> = args.split_whitespace().map(|arg| arg.trim_matches('"')).collect();
    if !words.contains(&"debugpy") {
        return None;
    }
    let i = words.iter().position(|w| *w == "--listen")?;
    host_port(words.get(i + 1)?)
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// A .NET app: the `dotnet` host, or an apphost next to its `<name>.runtimeconfig.json`.
pub fn is_dotnet(exe: &str) -> bool {
    let path = Path::new(exe);
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { return false };
    if stem == "dotnet" {
        return true;
    }
    path.is_absolute() && path.with_file_name(format!("{stem}.runtimeconfig.json")).is_file()
}

fn is_python(name: &str) -> bool {
    let n = name.strip_suffix(".exe").unwrap_or(name);
    n == "Python" || n.strip_prefix("python").is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

/// Classifies a process; `is_dotnet` and `is_go` are asked only for processes no
/// interpreter claims.
pub fn classify(
    p: &RawProcess,
    is_dotnet: impl Fn(&str) -> bool,
    is_go: impl Fn(&str) -> bool,
    native_adapter: &str,
) -> Option<AttachableProcess> {
    let name = file_name(&p.exe).to_owned();
    let make = |kind, adapter: &str, addr: Option<(Option<String>, u16)>| {
        let (host, port) = match addr {
            Some((h, p)) => (h, Some(p)),
            None => (None, None),
        };
        Some(AttachableProcess {
            pid: p.pid,
            name: name.clone(),
            command_line: p.args.clone(),
            kind,
            adapter: adapter.to_owned(),
            host,
            port,
        })
    };
    let normalized = if cfg!(windows) { name.to_ascii_lowercase() } else { name.clone() };
    let base = normalized.strip_suffix(".exe").unwrap_or(&normalized);
    if base == "java" || base == "javaw" {
        // Only JVMs started with a JDWP agent can be attached to.
        return jdwp_address(&p.args).and_then(|a| make(AttachKind::Java, "java-debug", Some(a)));
    }
    if base == "node" || base == "nodejs" {
        let address = inspect_address(&p.args);
        if cfg!(windows) && address.is_none() {
            return None;
        }
        return make(AttachKind::Node, "js-debug", address);
    }
    if is_python(&normalized) {
        return make(AttachKind::Python, "debugpy", debugpy_listen(&p.args));
    }
    if is_dotnet(&p.exe) {
        return make(AttachKind::Dotnet, "netcoredbg", None);
    }
    if is_go(&p.exe) {
        return make(AttachKind::Go, "delve", None);
    }
    make(AttachKind::Native, native_adapter, None)
}

const GO_BUILDINFO_MAGIC: &[u8] = b"\xff Go buildinf:";
/// Go binaries carry their build info near the start of the data segment.
const GO_SCAN_LIMIT: u64 = 96 << 20;

/// Whether `exe` is a Go binary (has a `Go buildinf:` header). System locations are skipped.
pub fn is_go_binary(exe: &str) -> bool {
    use std::io::Read;
    let skip = ["/System/", "/usr/", "/bin/", "/sbin/", "/Library/Apple/", "/Applications/"];
    if skip.iter().any(|p| exe.starts_with(p)) || is_windows_system(exe) || !Path::new(exe).is_absolute() {
        return false;
    }
    let Ok(file) = std::fs::File::open(exe) else { return false };
    let mut reader = std::io::BufReader::with_capacity(1 << 20, file.take(GO_SCAN_LIMIT));
    let finder = memchr::memmem::Finder::new(GO_BUILDINFO_MAGIC);
    let mut buf = vec![0u8; 1 << 20];
    let mut carry = Vec::new();
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) | Err(_) => return false,
            Ok(n) => n,
        };
        carry.extend_from_slice(&buf[..n]);
        if finder.find(&carry).is_some() {
            return true;
        }
        let keep = carry.len().min(GO_BUILDINFO_MAGIC.len() - 1);
        carry.drain(..carry.len() - keep);
    }
}

/// Windows' own and installed programs (`C:\Windows\…`, `C:\Program Files…`), like the
/// system locations skipped on Unix.
fn is_windows_system(exe: &str) -> bool {
    let lower = exe.to_ascii_lowercase();
    lower.get(1..).is_some_and(|rest| {
        rest.starts_with(":\\windows\\")
            || rest.starts_with(":\\program files\\")
            || rest.starts_with(":\\program files (x86)\\")
    })
}

/// The current user's processes (without this one).
#[cfg(unix)]
pub fn list_processes() -> IdeResult<Vec<RawProcess>> {
    use std::collections::HashMap;
    let ps = |fields: &str| -> IdeResult<String> {
        let out = ide_core::process::prepare(&mut std::process::Command::new("ps"))
            .args(["-x", "-ww", "-o", fields])
            .output()
            .map_err(|e| IdeError::unavailable(format!("cannot list processes: {e}")))?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let split = |line: &str| -> Option<(u32, String)> {
        let line = line.trim_start();
        let (pid, rest) = line.split_once(char::is_whitespace)?;
        Some((pid.parse().ok()?, rest.trim().to_owned()))
    };
    // `comm` is the executable path as started on macOS; on Linux it is truncated, so read /proc.
    let exes: HashMap<u32, String> =
        if cfg!(target_os = "linux") { HashMap::new() } else { ps("pid=,comm=")?.lines().filter_map(split).collect() };
    let me = std::process::id();
    Ok(ps("pid=,args=")?
        .lines()
        .filter_map(split)
        .filter(|(pid, _)| *pid != me)
        .map(|(pid, args)| {
            let exe = exe_path(pid)
                .or_else(|| exes.get(&pid).cloned())
                .or_else(|| std::fs::read_link(format!("/proc/{pid}/exe")).ok().map(|p| p.display().to_string()))
                .unwrap_or_else(|| args.split_whitespace().next().unwrap_or_default().to_owned());
            RawProcess { pid, exe, args }
        })
        .collect())
}

#[cfg(not(any(unix, windows)))]
pub fn list_processes() -> IdeResult<Vec<RawProcess>> {
    Err(IdeError::unavailable("process enumeration is not supported on this platform"))
}

/// The full executable path: `comm` keeps a relative path a process was started with.
#[cfg(target_os = "macos")]
fn exe_path(pid: u32) -> Option<String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer holds `PROC_PIDPATHINFO_MAXSIZE` bytes, as the call requires.
    let n = unsafe { libc::proc_pidpath(i32::try_from(pid).ok()?, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn exe_path(_pid: u32) -> Option<String> {
    None
}

/// Node's default inspector port, which `SIGUSR1` opens.
pub const NODE_INSPECTOR_PORT: u16 = 9229;

/// Turns on the inspector of a running Node process (`SIGUSR1`, as js-debug's process
/// picker does) and waits until it listens. Returns the inspector port.
#[cfg(unix)]
pub async fn enable_node_inspector(pid: u32) -> IdeResult<u16> {
    let mut kill = tokio::process::Command::new("kill");
    ide_core::process::prepare(kill.as_std_mut());
    let status = kill
        .args(["-USR1", &pid.to_string()])
        .status()
        .await
        .map_err(|e| IdeError::unavailable(format!("cannot signal process {pid}: {e}")))?;
    if !status.success() {
        return Err(IdeError::unavailable(format!("cannot signal process {pid}")));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if tokio::net::TcpStream::connect(("127.0.0.1", NODE_INSPECTOR_PORT)).await.is_ok() {
            return Ok(NODE_INSPECTOR_PORT);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err(IdeError::unavailable(format!(
        "process {pid} did not open its inspector on port {NODE_INSPECTOR_PORT} (is the port taken?)"
    )))
}

#[cfg(not(unix))]
pub async fn enable_node_inspector(pid: u32) -> IdeResult<u16> {
    Err(IdeError::unavailable(format!("start process {pid} with --inspect to attach to it")))
}

/// Attachable processes, sorted by kind then name. Blocking (enumerates processes and reads binaries).
pub fn attachable_processes() -> IdeResult<Vec<AttachableProcess>> {
    let cwd = std::env::temp_dir();
    let native = if adapter::resolve_binary("codelldb", &cwd).is_some() { "codelldb" } else { "lldb-dap" };
    let mut out = Vec::new();
    for process in list_processes()? {
        let Some(entry) = classify(&process, is_dotnet, is_go_binary, native) else { continue };
        #[cfg(windows)]
        if entry.kind == AttachKind::Native && windows::has_coreclr(entry.pid) {
            out.push(AttachableProcess { kind: AttachKind::Dotnet, adapter: "netcoredbg".into(), ..entry.clone() });
        }
        out.push(entry);
    }
    out.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

/// The Attach to Process candidates among the processes `root` started, parents first.
/// Blocking, like [`attachable_processes`].
pub fn attachable_descendants(root: u32) -> IdeResult<Vec<AttachableProcess>> {
    let order = ide_core::process::descendants(root);
    if order.is_empty() {
        return Ok(Vec::new());
    }
    let cwd = std::env::temp_dir();
    let native = if adapter::resolve_binary("codelldb", &cwd).is_some() { "codelldb" } else { "lldb-dap" };
    let mut out: Vec<AttachableProcess> = list_processes()?
        .iter()
        .filter(|p| order.contains(&p.pid))
        .filter_map(|p| classify(p, is_dotnet, is_go_binary, native))
        .collect();
    out.sort_by_key(|p| order.iter().position(|&pid| pid == p.pid));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(exe: &str, args: &str) -> RawProcess {
        RawProcess { pid: 7, exe: exe.into(), args: args.into() }
    }

    fn kind(exe: &str, args: &str) -> Option<(AttachKind, Option<u16>)> {
        classify(&raw(exe, args), |e| e.ends_with("/Api"), |e| e.ends_with("/gosrv"), "codelldb")
            .map(|p| (p.kind, p.port))
    }

    #[cfg(unix)]
    #[test]
    fn a_runs_candidates_are_the_processes_it_started() {
        let mut child = std::process::Command::new("sh").args(["-c", "sleep 30; true"]).spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let found = loop {
            let found = attachable_descendants(child.id()).unwrap();
            if !found.is_empty() || std::time::Instant::now() > deadline {
                break found;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        for p in &found {
            let _ = std::process::Command::new("kill").arg(p.pid.to_string()).status();
        }
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(found.iter().all(|p| p.pid != child.id()), "{found:?}");
        assert!(found.iter().any(|p| p.name == "sleep" && p.kind == AttachKind::Native), "{found:?}");
        assert!(attachable_descendants(u32::MAX - 1).unwrap().is_empty());
    }

    #[test]
    fn parses_jdwp_agents() {
        let a = "java -agentlib:jdwp=transport=dt_socket,server=y,suspend=n,address=*:5005 -jar app.jar";
        assert_eq!(jdwp_address(a), Some((None, 5005)));
        assert_eq!(
            jdwp_address("java -Xrunjdwp:transport=dt_socket,server=y,address=10.0.0.2:8000 X"),
            Some((Some("10.0.0.2".into()), 8000))
        );
        // A client-mode agent connects out; nothing to attach to.
        assert_eq!(jdwp_address("java -agentlib:jdwp=transport=dt_socket,server=n,address=5005 X"), None);
        assert_eq!(kind("/jdk/bin/java", a), Some((AttachKind::Java, Some(5005))));
        assert_eq!(kind("/jdk/bin/java", "java -jar app.jar"), None);
    }

    #[test]
    fn classifies_interpreters() {
        assert_eq!(kind("/usr/local/bin/node", "node --inspect server.js"), Some((AttachKind::Node, Some(9229))));
        assert_eq!(
            kind("/usr/local/bin/node", "node --inspect-brk=127.0.0.1:9333 a.js"),
            Some((AttachKind::Node, Some(9333)))
        );
        assert_eq!(kind("/usr/local/bin/node", "node a.js"), cfg!(unix).then_some((AttachKind::Node, None)));
        assert_eq!(kind("/usr/bin/python3.12", "python3.12 app.py"), Some((AttachKind::Python, None)));
        assert_eq!(
            kind("/usr/bin/python3", "python3 -m debugpy --listen 5678 --wait-for-client app.py"),
            Some((AttachKind::Python, Some(5678)))
        );
        assert_eq!(
            kind("/Library/Frameworks/Python.framework/Versions/3.12/Resources/Python.app/Contents/MacOS/Python", "x"),
            Some((AttachKind::Python, None))
        );
        assert_eq!(kind("/home/me/Api", "./Api"), Some((AttachKind::Dotnet, None)));
        assert_eq!(kind("/home/me/gosrv", "./gosrv"), Some((AttachKind::Go, None)));
        assert_eq!(kind("/home/me/a.out", "./a.out"), Some((AttachKind::Native, None)));
        assert!(!is_python("pythonista"));
    }

    #[cfg(windows)]
    #[test]
    fn classifies_windows_executables() {
        assert_eq!(
            kind(r"C:\Program Files\nodejs\Node.EXE", r#""C:\Program Files\nodejs\Node.EXE" "--inspect=9230" app.js"#),
            Some((AttachKind::Node, Some(9230)))
        );
        assert_eq!(kind(r"C:\Program Files\nodejs\Node.EXE", "node app.js"), None);
        assert_eq!(
            kind(r"C:\Tools\PYTHON.EXE", r#"python -m "debugpy" --listen "127.0.0.1:5678" app.py"#),
            Some((AttachKind::Python, Some(5678)))
        );
        assert_eq!(
            kind(r"C:\Tools\JAVA.EXE", r#"java "-agentlib:jdwp=transport=dt_socket,server=y,address=*:5005" Main"#),
            Some((AttachKind::Java, Some(5005)))
        );
    }

    #[cfg(windows)]
    #[test]
    fn lists_windows_processes() {
        let mut child = ide_core::process::prepare(&mut std::process::Command::new("cmd.exe"))
            .args(["/d", "/q", "/k", "rem openidea-attach-测试"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let list = attachable_processes();
        let _ = child.kill();
        let _ = child.wait();
        let list = list.unwrap();
        let found = list.iter().find(|p| p.pid == pid).expect("cmd.exe is listed");
        assert_eq!(found.kind, AttachKind::Native);
        assert!(found.name.eq_ignore_ascii_case("cmd.exe"));
        assert!(found.command_line.contains("openidea-attach-测试"));
        assert!(list.iter().all(|p| p.pid != std::process::id()));
    }

    #[test]
    fn detects_dotnet_hosts_and_apphosts() {
        let dir = std::env::temp_dir().join(format!("openidea-attach-dotnet-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let app = dir.join("Api");
        std::fs::write(&app, b"").unwrap();
        std::fs::write(dir.join("Api.runtimeconfig.json"), b"{}").unwrap();
        let tool = dir.join("tool");
        std::fs::write(&tool, b"").unwrap();
        assert!(is_dotnet(app.to_str().unwrap()));
        assert!(!is_dotnet(tool.to_str().unwrap()));
        assert!(is_dotnet("/usr/local/share/dotnet/dotnet"));
        assert!(is_dotnet("dotnet"));
        assert!(!is_dotnet("Api"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn skips_windows_system_programs() {
        assert!(is_windows_system(r"C:\Windows\System32\svchost.exe"));
        assert!(is_windows_system(r"c:\program files (x86)\App\app.exe"));
        assert!(!is_windows_system(r"D:\src\srv\srv.exe"));
        assert!(!is_windows_system("/usr/bin/true"));
    }

    #[test]
    fn detects_go_binaries_by_buildinfo() {
        let dir = std::env::temp_dir().join(format!("openidea-attach-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let go = dir.join("gobin");
        let mut bytes = vec![0u8; (1 << 20) - 5];
        bytes.extend_from_slice(GO_BUILDINFO_MAGIC);
        std::fs::write(&go, &bytes).unwrap();
        let other = dir.join("cbin");
        std::fs::write(&other, vec![0u8; 4096]).unwrap();
        assert!(is_go_binary(go.to_str().unwrap()));
        assert!(!is_go_binary(other.to_str().unwrap()));
        assert!(!is_go_binary("/usr/bin/true"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn lists_own_processes() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let list = list_processes().unwrap();
        let _ = child.kill();
        let _ = child.wait();
        let found = list.iter().find(|p| p.pid == child.id()).expect("sleep is listed");
        assert!(found.args.contains("sleep 30"));
        assert!(found.exe.ends_with("sleep"));
        assert!(list.iter().all(|p| p.pid != std::process::id()));
    }
}

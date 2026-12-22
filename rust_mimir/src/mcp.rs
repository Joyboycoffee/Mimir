//! Mimir for other AI tools on this PC (Claude Code, Antigravity ...): `mimir.exe mcp` is a small MCP server over
//! stdin and stdout. It hands each call to the Mimir that is running, through a named pipe that takes no calls from
//! the network, and offers only four things: say something, show something in the pill, ask the user a question out
//! loud, and Mimir's state. It cannot switch, type, click or read anything.
//!
//! Protocol: https://modelcontextprotocol.io/specification/2026-07-28 (one request at a time, `server/discover`) and
//! the versions before it that start with `initialize`.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const PIPE: &str = r"\\.\pipe\mimir-voice-assistant";
const NEW: &str = "2026-07-28";
const OLD: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// The longest text that is said or shown.
const LONGEST: usize = 600;

fn tools() -> Value {
    let me = crate::personal::me();
    let text = |what: &str| json!({"type": "object", "properties": {"text": {"type": "string", "description": what}}, "required": ["text"]});
    json!([
        {
            "name": "say",
            "title": "Say it out loud",
            "description": format!("Mimir, the voice assistant on {me}'s PC, says a short text out loud. For news he should hear away from the screen: a long task is done, or it is stuck. One or two short sentences."),
            "inputSchema": text("What to say, in plain words, at most 600 characters")
        },
        {
            "name": "show",
            "title": "Show it on the screen",
            "description": "Shows a few words for a few seconds in Mimir's pill at the top of the screen, silently.",
            "inputSchema": text("A few words")
        },
        {
            "name": "ask",
            "title": "Ask out loud",
            "description": format!("Mimir asks {me} a question out loud, listens, and returns the words of his answer. Only for a decision that is his to make. It can take a minute; with no answer the result says so."),
            "inputSchema": text("One short question")
        },
        {
            "name": "status",
            "title": "What Mimir is doing",
            "description": "Whether Mimir is listening, speaking or muted, and the timers that are running.",
            "inputSchema": {"type": "object", "properties": {}}
        }
    ])
}

fn about() -> String {
    let me = crate::personal::me();
    format!("Mimir is the voice assistant on {me}'s Windows PC. Use `say` for something he should hear, `show` for a quiet note on his screen, `ask` for a question he answers by voice.")
}

/// The answer to one line of input; None for a notification.
fn answer(line: &str, call: &dyn Fn(&str, &str) -> Result<String, String>) -> Option<Value> {
    let Ok(req) = serde_json::from_str::<Value>(line) else {
        return Some(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}}));
    };
    let id = req.get("id").filter(|i| !i.is_null())?.clone();
    let error = |code: i64, message: &str, data: Value| {
        let mut e = json!({"code": code, "message": message});
        if !data.is_null() {
            e["data"] = data;
        }
        Some(json!({"jsonrpc": "2.0", "id": id.clone(), "error": e}))
    };
    let params = &req["params"];
    // a request of the new kind names its version itself
    let version = params["_meta"]["io.modelcontextprotocol/protocolVersion"].as_str();
    let method = req["method"].as_str().unwrap_or("");
    if let Some(v) = version.filter(|v| *v != NEW && !OLD.contains(v)) {
        let mut all = vec![NEW];
        all.extend(OLD);
        return error(-32022, "Unsupported protocol version", json!({"supported": all, "requested": v}));
    }
    let me = json!({"name": "mimir", "title": "Mimir", "version": env!("CARGO_PKG_VERSION")});
    let mut result = match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or("");
            let v = OLD.iter().find(|o| **o == asked).unwrap_or(&OLD[0]);
            json!({"protocolVersion": v, "capabilities": {"tools": {}}, "serverInfo": me, "instructions": about()})
        }
        "server/discover" => {
            json!({"supportedVersions": [NEW], "capabilities": {"tools": {}}, "instructions": about(), "ttlMs": 3600000, "cacheScope": "public"})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools(), "ttlMs": 3600000, "cacheScope": "public"}),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            if !["say", "show", "ask", "status"].contains(&name) {
                return error(-32602, &format!("Unknown tool: {}", name), Value::Null);
            }
            let text = params["arguments"]["text"].as_str().unwrap_or("").trim();
            let (said, failed) = if text.is_empty() && name != "status" {
                ("There is no text in the call.".to_string(), true)
            } else {
                match call(name, text) {
                    Ok(t) => (t, false),
                    Err(e) => (e, true),
                }
            };
            json!({"content": [{"type": "text", "text": said}], "isError": failed})
        }
        _ => return error(-32601, "Method not found", Value::Null),
    };
    if version == Some(NEW) {
        result["resultType"] = json!("complete");
        result["_meta"] = json!({"io.modelcontextprotocol/serverInfo": me});
    }
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// `mimir.exe mcp`: answers requests on stdin until it closes.
pub fn run_stdio() {
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(a) = answer(&line, &call_mimir) {
            let mut out = std::io::stdout().lock();
            if writeln!(out, "{}", a).and_then(|_| out.flush()).is_err() {
                return;
            }
        }
    }
}

/// Hands a call to the Mimir that is running.
fn call_mimir(what: &str, text: &str) -> Result<String, String> {
    let started = Instant::now();
    let mut pipe = loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(PIPE) {
            Ok(p) => break p,
            // all its ends are taken for a moment (ERROR_PIPE_BUSY)
            Err(e) if e.raw_os_error() == Some(231) && started.elapsed() < Duration::from_secs(5) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => return Err("Mimir isn't running on this PC right now.".into()),
        }
    };
    writeln!(pipe, "{}", json!({"do": what, "text": text})).map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(pipe).read_line(&mut line).map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&line).map_err(|_| "Mimir gave no answer.".to_string())?;
    let words = v["text"].as_str().unwrap_or("").to_string();
    if v["ok"].as_bool() == Some(true) { Ok(words) } else { Err(words) }
}

// ---------------------------------------------------------------- in the Mimir that is running

/// Something to say or ask, for the voice thread; the answer goes back through `reply`.
pub struct Job {
    pub text: String,
    pub is_question: bool,
    pub reply: mpsc::Sender<Result<String, String>>,
}

/// Opens the pipe and hands what comes in to the voice thread. `status`: Mimir's state in words.
pub fn serve(jobs: mpsc::Sender<Job>, status: impl Fn() -> String + Send + Sync + 'static) {
    let status = std::sync::Arc::new(status);
    let _ = std::thread::Builder::new().name("mimir-mcp-pipe".into()).spawn(move || unsafe {
        let mut first = true;
        loop {
            let Some(end) = open_end(first) else {
                if first {
                    crate::log("The pipe for other AI tools could not be opened");
                }
                return;
            };
            first = false;
            let (jobs, status) = (jobs.clone(), status.clone());
            std::thread::spawn(move || talk(end, &jobs, &*status));
        }
    });
}

/// One end of the pipe, with a caller on it. Only people signed in at this PC may call, nobody from the network.
unsafe fn open_end(first: bool) -> Option<std::fs::File> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
    use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    // the owner everything, people at this PC read and write
    let rights = wide("D:P(A;;GA;;;OW)(A;;GRGW;;;IU)");
    let mut sd: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    if ConvertStringSecurityDescriptorToSecurityDescriptorW(rights.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) == 0 {
        return None;
    }
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd as _, bInheritHandle: 0 };
    let name = wide(PIPE);
    let open = PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    let h = CreateNamedPipeW(name.as_ptr(), open, PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 4, 4096, 8192, 0, &sa);
    LocalFree(sd as _);
    if h == INVALID_HANDLE_VALUE {
        return None;
    }
    if ConnectNamedPipe(h, std::ptr::null_mut()) == 0 && GetLastError() != ERROR_PIPE_CONNECTED {
        CloseHandle(h);
        // a caller that left at once: the next one gets a new end
        std::thread::sleep(Duration::from_millis(50));
        return open_end(false);
    }
    Some(std::fs::File::from_raw_handle(h as _))
}

fn talk(end: std::fs::File, jobs: &mpsc::Sender<Job>, status: &(dyn Fn() -> String + Send + Sync)) {
    use std::os::windows::io::AsRawHandle;
    let mut line = String::new();
    if BufReader::new((&end).take(8192)).read_line(&mut line).is_err() {
        return;
    }
    let v: Value = serde_json::from_str(&line).unwrap_or_default();
    let text: String = v["text"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(LONGEST).collect();
    let text = text.trim().to_string();
    let what = v["do"].as_str().unwrap_or("");
    let res = match what {
        "status" => Ok(status()),
        _ if text.is_empty() => Err("There is no text in the call.".to_string()),
        "show" => {
            crate::log(&format!("Another tool showed: {}", text));
            crate::overlay::note(&text);
            Ok("Shown.".to_string())
        }
        "say" | "ask" if too_often() => Err("Mimir has spoken for other tools 6 times in the last minute. Wait a little.".to_string()),
        "say" | "ask" => {
            let (tx, rx) = mpsc::channel();
            let is_question = what == "ask";
            let sent = jobs.send(Job { text, is_question, reply: tx });
            let wait = Duration::from_secs(if is_question { 120 } else { 60 });
            match sent.map(|_| rx.recv_timeout(wait)) {
                Ok(Ok(r)) => r,
                _ => Err("Mimir is busy and did not get to it.".to_string()),
            }
        }
        _ => Err("Mimir does not know that call.".to_string()),
    };
    let (ok, words) = match res {
        Ok(t) => (true, t),
        Err(t) => (false, t),
    };
    let _ = writeln!(&end, "{}", json!({"ok": ok, "text": words}));
    // the caller has read it all before the pipe goes
    unsafe {
        windows_sys::Win32::Storage::FileSystem::FlushFileBuffers(end.as_raw_handle() as _);
        windows_sys::Win32::System::Pipes::DisconnectNamedPipe(end.as_raw_handle() as _);
    }
}

/// A tool that runs in circles does not talk without end: 6 times a minute.
fn too_often() -> bool {
    static SPOKEN: std::sync::Mutex<Vec<Instant>> = std::sync::Mutex::new(Vec::new());
    let mut s = SPOKEN.lock().unwrap_or_else(|e| e.into_inner());
    s.retain(|t| t.elapsed() < Duration::from_secs(60));
    if s.len() >= 6 {
        return true;
    }
    s.push(Instant::now());
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(line: &str) -> Value {
        answer(line, &|what, text| if text == "fail" { Err("no".into()) } else { Ok(format!("{}:{}", what, text)) }).unwrap_or_default()
    }

    #[test]
    fn older_clients_start_with_initialize() {
        let a = ask(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"x","version":"1"}}}"#);
        assert_eq!(a["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(a["id"], 1);
        assert!(a["result"]["capabilities"]["tools"].is_object());
        let a = ask(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#);
        assert_eq!(a["result"]["protocolVersion"], "2025-11-25");
        assert!(answer(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, &|_, _| Ok(String::new())).is_none());
        let a = ask(r#"{"jsonrpc":"2.0","id":"b","method":"tools/list"}"#);
        assert_eq!(a["result"]["tools"].as_array().unwrap().len(), 4);
        assert_eq!(a["id"], "b");
        assert!(a["result"]["resultType"].is_null());
    }

    #[test]
    fn newer_clients_name_the_version_in_each_request() {
        let meta = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}"#;
        let a = ask(&format!(r#"{{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{{{}}}}}"#, meta));
        assert_eq!(a["result"]["supportedVersions"][0], "2026-07-28");
        assert_eq!(a["result"]["resultType"], "complete");
        assert_eq!(a["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "mimir");
        let a = ask(&format!(r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"say","arguments":{{"text":"Build done"}},{}}}}}"#, meta));
        assert_eq!(a["result"]["content"][0]["text"], "say:Build done");
        assert_eq!(a["result"]["isError"], false);
        let a = ask(&format!(r#"{{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{{{}}}}}"#, meta.replace("2026-07-28", "1900-01-01")));
        assert_eq!(a["error"]["code"], -32022);
        assert_eq!(a["error"]["data"]["requested"], "1900-01-01");
    }

    #[test]
    fn calls_that_cannot_work() {
        assert_eq!(ask("not json")["error"]["code"], -32700);
        assert_eq!(ask(r#"{"jsonrpc":"2.0","id":1,"method":"resources/list"}"#)["error"]["code"], -32601);
        assert_eq!(ask(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"press_keys"}}"#)["error"]["code"], -32602);
        assert_eq!(ask(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"say","arguments":{}}}"#)["result"]["isError"], true);
        assert_eq!(ask(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"say","arguments":{"text":"fail"}}}"#)["result"]["isError"], true);
    }
}

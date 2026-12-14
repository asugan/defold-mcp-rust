//! Black-box MCP tests over stdio. Defold, a display and the network are needed only for ignored tests.
use serde_json::{Value as V, json};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use url::Url;

fn fixture(name: &str) -> TempDir {
    let dir = tempfile::Builder::new()
        .prefix("defold test ")
        .tempdir()
        .unwrap();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    for f in walkdir::WalkDir::new(&root) {
        let f = f.unwrap();
        let target = dir.path().join(f.path().strip_prefix(&root).unwrap());
        if f.file_type().is_dir() {
            fs::create_dir_all(target).unwrap();
        } else {
            fs::copy(f.path(), target).unwrap();
        }
    }
    dir
}
struct Client {
    child: Child,
    rx: mpsc::Receiver<V>,
    pending: HashMap<u64, V>,
    id: u64,
    roots: Vec<PathBuf>,
}
impl Client {
    fn start(dir: &Path, pin: bool, roots: bool) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_defold-mcp"));
        cmd.current_dir(dir)
            .env_remove("DEFOLD_PROJECT_ROOT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if pin {
            cmd.arg("--project").arg(dir);
        }
        let mut child = cmd.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx
                    .send(serde_json::from_str(&line.unwrap()).unwrap())
                    .is_err()
                {
                    break;
                }
            }
        });
        let mut c = Self {
            child,
            rx,
            pending: HashMap::new(),
            id: 0,
            roots: vec![],
        };
        let caps = if roots {
            json!({"roots":{"listChanged":true}})
        } else {
            json!({})
        };
        let r=c.request("initialize",json!({"protocolVersion":"2025-06-18","capabilities":caps,"clientInfo":{"name":"integration","version":"1"}}));
        assert_eq!(r["serverInfo"]["name"], "defold-mcp");
        c.send(json!({"method":"notifications/initialized"}));
        c
    }
    fn send(&mut self, mut v: V) {
        v["jsonrpc"] = json!("2.0");
        writeln!(self.child.stdin.as_mut().unwrap(), "{v}").unwrap();
    }
    fn begin(&mut self, method: &str, params: V) -> u64 {
        self.id += 1;
        self.send(json!({"method":method,"id":self.id,"params":params}));
        self.id
    }
    fn receive(&mut self, id: u64) -> V {
        loop {
            if let Some(v) = self.pending.remove(&id) {
                assert!(v.get("error").is_none(), "{v}");
                return v["result"].clone();
            }
            let v = self.rx.recv_timeout(Duration::from_secs(60)).unwrap();
            if v["method"] == "roots/list" {
                let roots: Vec<_> = self
                    .roots
                    .iter()
                    .map(|p| json!({"uri":Url::from_file_path(p).unwrap().to_string()}))
                    .collect();
                self.send(json!({"id":v["id"],"result":{"roots":roots}}));
            } else if let Some(n) = v["id"].as_u64() {
                self.pending.insert(n, v);
            }
        }
    }
    fn request(&mut self, method: &str, params: V) -> V {
        let id = self.begin(method, params);
        self.receive(id)
    }
    fn start_call(&mut self, name: &str, args: V) -> u64 {
        self.begin(
            "tools/call",
            json!({"name":format!("defold_{name}"),"arguments":args}),
        )
    }
    fn finish(&mut self, id: u64) -> V {
        let r = self.receive(id);
        let v: V = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(r["isError"], v["success"] != true);
        v
    }
    fn call(&mut self, name: &str, args: V) -> V {
        let id = self.start_call(name, args);
        self.finish(id)
    }
    fn ok(&mut self, name: &str, args: V) -> V {
        let v = self.call(name, args);
        assert_eq!(v["success"], true, "{name}: {v}");
        v["data"].clone()
    }
    fn fail(&mut self, name: &str, args: V) -> V {
        let v = self.call(name, args);
        assert_eq!(v["success"], false, "{name}: {v}");
        v
    }
    fn close(&mut self) {
        self.child.stdin.take();
        let start = Instant::now();
        while self.child.try_wait().unwrap().is_none() {
            assert!(
                start.elapsed() < Duration::from_secs(6),
                "Server did not exit on EOF"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.child.stdin.take();
        if thread::panicking() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

#[test]
fn discovery_and_descriptors() {
    let dir = fixture("arena");
    let second = fixture("play-project");
    let empty = tempfile::tempdir().unwrap();
    let mut c = Client::start(empty.path(), false, true);
    let tools = c.request("tools/list", json!({}));
    assert_eq!(tools["tools"].as_array().unwrap().len(), 34);
    assert_eq!(
        c.request("resources/list", json!({}))["resources"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        c.request("prompts/list", json!({}))["prompts"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert!(c.request("prompts/get",json!({"name":"defold_debug_game"}))["messages"][0]["content"]["text"].as_str().unwrap().contains("defold_build"));
    c.fail("write_file", json!({"path":"stray.txt","content":"oops"}));
    assert!(!empty.path().join("stray.txt").exists());
    c.roots = vec![
        dir.path().join("main"),
        dir.path().join("player"),
        dir.path().join("removed"),
    ];
    assert_eq!(c.ok("get_project", json!({}))["path"], json!(dir.path()));
    c.roots.push(second.path().into());
    assert!(
        c.fail("get_project", json!({}))["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Multiple Defold projects")
    );
    c.ok(
        "set_project",
        json!({"path":second.path().join("game.project")}),
    );
    c.fail("set_project", json!({"path":empty.path()}));
    let resource = c.request("resources/read", json!({"uri":"defold://project"}));
    let data: V = serde_json::from_str(resource["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(data["data"]["path"], json!(second.path()));
    assert_eq!(
        c.ok("get_input_bindings", json!({}))["bindings"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    fs::remove_file(second.path().join("game.project")).unwrap();
    c.fail("get_project", json!({}));
    assert_eq!(
        c.ok("set_project", json!({"path":"auto"}))["path"],
        json!(dir.path())
    );
    // A failed "auto" still leaves explicit selection mode.
    fs::write(second.path().join("game.project"), "[project]\n").unwrap();
    c.ok("set_project", json!({"path":second.path()}));
    c.roots = vec![empty.path().into()];
    c.fail("set_project", json!({"path":"auto"}));
    c.fail("get_project", json!({}));
    c.close();
}
#[cfg(target_os = "linux")]
#[test]
fn sigterm_with_stdin_still_open() {
    use rustix::process::{Pid, Signal, kill_process};
    let dir = fixture("arena");
    let mut c = Client::start(dir.path(), true, false);
    c.ok("get_project", json!({}));
    kill_process(Pid::from_raw(c.child.id() as i32).unwrap(), Signal::TERM).unwrap();
    let start = Instant::now();
    loop {
        if let Some(status) = c.child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(3));
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn pin_and_cwd() {
    let dir = fixture("arena");
    let mut c = Client::start(dir.path(), true, true);
    assert_eq!(
        c.request("tools/list", json!({}))["tools"]
            .as_array()
            .unwrap()
            .len(),
        33
    );
    c.fail("set_project", json!({"path":"auto"}));
    assert_eq!(c.ok("get_project", json!({}))["name"], "Arena");
    let mut c = Client::start(&dir.path().join("main"), false, false);
    assert_eq!(c.ok("get_project", json!({}))["path"], json!(dir.path()));
}
#[test]
fn file_edits_and_search() {
    let dir = fixture("arena");
    let mut c = Client::start(dir.path(), true, false);
    c.ok(
        "create_file",
        json!({"path":"new/test.lua","content":"aa\naa\n"}),
    );
    c.fail("create_file", json!({"path":"new/test.lua"}));
    assert_eq!(
        c.fail(
            "apply_patch",
            json!({"path":"new/test.lua","operation":"replace","oldText":"aa","newText":"abc"})
        )["error"]["code"],
        "AMBIGUOUS_PATCH"
    );
    c.ok(
        "write_file",
        json!({"path":"new/test.lua","content":"one\ntwo"}),
    );
    for patch in [
        json!({"operation":"insert_before","oldText":"one","newText":"before"}),
        json!({"operation":"insert_after","oldText":"two","newText":"after"}),
        json!({"operation":"replace_lines","startLine":2,"endLine":3,"newText":"middle"}),
        json!({"operation":"delete_lines","startLine":3,"endLine":3}),
        json!({"operation":"replace","oldText":"before","newText":"ü"}),
    ] {
        let mut patch = patch;
        patch["path"] = json!("new/test.lua");
        c.ok("apply_patch", patch);
    }
    let read = c.ok("read_file", json!({"path":"new/test.lua"}));
    assert_eq!(read["contents"], "ü\nmiddle");
    assert_eq!(read["size"], 9);
    assert_eq!(
        c.ok("search", json!({"query":"MIDDLE","extensions":[".lua"]}))["matches"][0]["line"],
        2
    );
    assert_eq!(
        c.ok("list_files", json!({"path":"new"}))["entries"][0]["relativePath"],
        "new/test.lua"
    );
    assert_eq!(
        fs::read_dir(dir.path().join(".defold-mcp-backups"))
            .unwrap()
            .count(),
        6
    );
    assert_eq!(
        c.fail("delete_file", json!({"path":"new"}))["error"]["code"],
        "MISSING_CONFIRMATION"
    );
    c.ok("delete_file", json!({"path":"new","confirm":true}));
    assert!(!dir.path().join("new").exists());
    c.ok("git_status", json!({}));
}
#[test]
fn project_boundary() {
    let dir = fixture("arena");
    let outside = tempfile::tempdir().unwrap();
    let mut c = Client::start(dir.path(), true, false);
    for p in ["../other", "C:\\outside", "/outside", "bad\0file"] {
        c.fail("write_file", json!({"path":p,"content":"test"}));
    }
    c.fail("delete_file", json!({"path":".","confirm":true}));
    c.fail("dependencies", json!({"path":"../other"}));
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(outside.path(), dir.path().join("jump")).unwrap();
        symlink(outside.path(), dir.path().join(".defold-mcp-backups")).unwrap();
        c.fail("create_file", json!({"path":"jump/new/more.txt"}));
        c.fail(
            "write_file",
            json!({"path":"game.project","content":"test"}),
        );
        symlink(outside.path().join("absent"), dir.path().join("broken")).unwrap();
        c.fail("write_file", json!({"path":"broken","content":"test"}));
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }
}
#[test]
fn resources_and_analysis() {
    let dir = fixture("arena");
    let mut c = Client::start(dir.path(), true, false);
    assert_eq!(
        c.ok("project_context", json!({}))["inputBindings"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    // art/player.atlas points at an image the fixture deliberately omits.
    let diagnostics = c.ok("validate", json!({}));
    assert_eq!(diagnostics["diagnostics"].as_array().unwrap().len(), 1);
    assert_eq!(
        diagnostics["diagnostics"][0]["message"],
        "Missing dependency: art/player.png"
    );
    assert_eq!(
        c.ok("analyze_project", json!({}))["missingResources"][0]["resource"],
        "art/player.png"
    );
    assert_eq!(
        c.ok("dependencies", json!({"path":"main/main.collection"}))["direct"],
        json!(["player/player.script"])
    );
    let lua = "-- go.fake()\nlocal lib = require 'some.lib'\nfunction init(self)\n msg.post(\n  '#sprite', 'enable')\nend";
    c.ok(
        "create_file",
        json!({"path":"main/test.script","content":lua}),
    );
    let data = c.ok("analyze_lua", json!({"path":"main/test.script"}));
    assert_eq!(data["functions"], json!(["init"]));
    assert_eq!(data["goCalls"], json!([]));
    assert_eq!(data["requires"], json!(["some.lib"]));
    assert_eq!(data["msgPosts"], json!(["#sprite -> enable"]));
    c.ok(
        "write_file",
        json!({"path":"main/test.script","content":"function init( invalid syntax"}),
    );
    assert_eq!(
        c.ok("validate", json!({"path":"main/test.script"}))["diagnostics"][0]["severity"],
        "error"
    );
    c.ok("create_collection", json!({"path":"new.collection"}));
    for id in ["one", "two { \" }", "three"] {
        c.ok(
            "add_game_object_to_collection",
            json!({"collection":"new.collection","id":id,"position":{"x":7}}),
        );
    }
    c.fail(
        "remove_game_object_from_collection",
        json!({"collection":"new.collection","id":"one"}),
    );
    c.ok(
        "remove_game_object_from_collection",
        json!({"collection":"new.collection","id":"two { \" }","confirm":true}),
    );
    let data = c.ok("read_collection", json!({"path":"new.collection"}));
    assert_eq!(data["gameObjects"][1]["id"], "three");
    assert_eq!(data["gameObjects"][0]["position"]["x"], 7.0);
    c.ok("create_gui", json!({"path":"test.gui"}));
    c.ok(
        "create_gui_node",
        json!({"gui":"test.gui","id":"caption","type":"text","text":"text\n\"quote\""}),
    );
    c.ok(
        "add_input_binding",
        json!({"input":"KEY_A","action":"left"}),
    );
    assert_eq!(
        c.ok("get_input_bindings", json!({}))["bindings"][4]["input"],
        "KEY_A"
    );
}
#[test]
fn invalid_input_and_process_scope() {
    let dir = fixture("arena");
    let mut c = Client::start(dir.path(), true, false);
    for tool in ["stop", "get_process_output", "screenshot", "key", "click"] {
        c.fail(tool, json!({"processId":1,"x":0,"y":0,"key":"RIGHT"}));
    }
    for step in [
        json!({"type":"key","key":"CTRL+C"}),
        json!({"type":"click","x":-1,"y":0}),
        json!({"type":"drag"}),
        json!({"type":"wait","durationMs":10001}),
    ] {
        let v = c.fail(
            "play_sequence",
            json!({"processId":1,"steps":[{"type":"wait","durationMs":10},step]}),
        );
        assert_eq!(v["data"]["failedStepIndex"], 1);
    }
    let v = c.fail(
        "play_sequence",
        json!({"processId":1,"steps":vec![json!({"type":"wait","durationMs":10000});4]}),
    );
    assert_eq!(v["data"]["failedStepIndex"], 3);
    assert_eq!(
        c.fail("key", json!({"processId":1,"key":"F12"}))["error"]["code"],
        "PROCESS_NOT_FOUND"
    );
    assert_eq!(
        c.ok(
            "get_build_errors",
            json!({"output":"foo.script:4:5: syntax error"})
        )["diagnostics"][0],
        json!({"file":"foo.script","line":4,"column":5,"message":"syntax error","severity":"error"})
    );
}

#[test]
#[ignore = "requires DEFOLD_PATH with packages/bob.jar"]
fn build_with_bob() {
    let dir = fixture("arena");
    let mut c = Client::start(dir.path(), true, false);
    c.ok(
        "add_game_object_to_collection",
        json!({"collection":"main/main.collection","id":"example"}),
    );
    c.ok(
        "add_input_binding",
        json!({"input":"KEY_A","action":"left"}),
    );
    c.ok(
        "create_gui",
        json!({"path":"hud.gui","script":"/main/hud.gui_script"}),
    );
    c.ok(
        "create_gui_node",
        json!({"gui":"hud.gui","id":"score","type":"text","text":"Score"}),
    );
    let mut collection = fs::OpenOptions::new()
        .append(true)
        .open(dir.path().join("main/main.collection"))
        .unwrap();
    writeln!(collection, r#"embedded_instances {{ id: "hud" data: "components {{ id: \"gui\" component: \"/hud.gui\" }}" }}"#).unwrap();
    c.ok("build", json!({}));
    assert!(dir.path().join("build/default/game.projectc").is_file());
    assert!(dir.path().join("build/default/hud.guic").is_file());
}
#[cfg(target_os = "linux")]
#[path = "support/runtime.rs"]
mod runtime;

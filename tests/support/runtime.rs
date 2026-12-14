use super::*;
use base64::{Engine, prelude::BASE64_STANDARD};
use x11rb::{COPY_FROM_PARENT, CURRENT_TIME, connection::Connection, protocol::xproto::*};

fn poll(mut predicate: impl FnMut() -> bool) {
    let start = Instant::now();
    while !predicate() {
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "Timed out waiting for game"
        );
        thread::sleep(Duration::from_millis(40));
    }
}
impl Client {
    fn shot(&mut self, pid: &V) -> (usize, usize, Vec<u8>) {
        let id = self.start_call("screenshot", json!({"processId":pid}));
        let r = self.receive(id);
        let image = &r["content"][0];
        assert_eq!(image["mimeType"], "image/png", "{r}");
        let bytes = BASE64_STANDARD
            .decode(image["data"].as_str().unwrap())
            .unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .unwrap();
        let mut rgb = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut rgb).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgb);
        (info.width as usize, info.height as usize, rgb)
    }
    fn log(&mut self, pid: &V) -> String {
        self.ok("get_process_output", json!({"processId":pid}))["output"]
            .as_str()
            .unwrap()
            .to_string()
    }
    fn game_stopped(&mut self, pid: &V) {
        self.ok("stop", json!({"processId":pid}));
        poll(|| self.ok("get_process_output", json!({"processId":pid}))["status"] == "exited");
        self.fail("stop", json!({"processId":pid}));
        assert_eq!(self.ok("list_processes", json!({}))["processes"], json!([]));
    }
}
#[test]
#[ignore = "requires Defold and a private X11 display"]
fn engine_logs_and_cleanup() {
    let dir = fixture("arena");
    let mut c = Client::start(dir.path(), false, false);
    let path = dir.path().join("player/player.script");
    fs::write(&path,"function init(self)\n print('runtime ready')\n timer.delay(0.8, false, function()\n error('intentional runtime error')\n end)\nend").unwrap();
    c.fail("run", json!({"build":false}));
    let game = c.ok("run", json!({}));
    let pid = &game["processId"];
    let other = fixture("play-project");
    c.ok("set_project", json!({"path":other.path()}));
    poll(|| {
        let v = c.call("get_process_output", json!({"processId":pid}));
        assert_eq!(v["data"]["status"], "running", "{v}");
        v["diagnostics"].as_array().unwrap().contains(&json!({"severity":"error","file":"player/player.script","line":4,"message":"SCRIPT: intentional runtime error"}))
    });
    c.shot(pid);
    c.game_stopped(pid);
    assert!(c.log(pid).contains("stack traceback"));
    assert!(!Path::new(game["command"].as_str().unwrap()).exists());
    c.ok("set_project", json!({"path":"auto"}));
    let game = c.ok("run", json!({"build":false}));
    c.close();
    assert!(!Path::new(game["command"].as_str().unwrap()).exists());
    assert!(!Path::new(&format!("/proc/{}", game["processId"])).exists());
    let mut c = Client::start(dir.path(), true, false);
    fs::write(&path, "function init( invalid syntax").unwrap();
    assert_eq!(c.fail("run", json!({}))["error"]["code"], "BUILD_FAILED");
}
fn scene((w, h, rgb): &(usize, usize, Vec<u8>), moved: bool) -> bool {
    let channel = |x: usize, y: usize, k: usize| rgb[((y * h / 600) * w + x * w / 800) * 3 + k];
    channel(if moved { 240 } else { 200 }, 120, 2) > 220
        && channel(if moved { 320 } else { 120 }, 400, 0) > 220
        && channel(if moved { 200 } else { 240 }, 120, 2) < 50
        && channel(if moved { 120 } else { 320 }, 400, 0) < 50
}
#[test]
#[ignore = "moves the real pointer; use a dedicated local X11 display"]
fn focused_game_input() {
    let dir = fixture("play-project");
    let mut c = Client::start(dir.path(), true, false);
    for run in 0..2 {
        let game = c.ok("run", json!({"build":run==0}));
        let pid = &game["processId"];
        poll(|| c.log(pid).contains("play ready"));
        poll(|| scene(&c.shot(pid), false));
        let (w, h, _) = c.shot(pid);
        let at = |x: usize, y: usize| json!({"x":x*w/800,"y":y*h/600});
        let mut click = at(400, 300);
        click["type"] = json!("click");
        let drag = json!({"type":"drag","from":at(120,400),"to":at(320,400),"durationMs":350});
        let bad = c.fail(
            "play_sequence",
            json!({"processId":pid,"steps":[click,{"type":"click","x":w,"y":0}]}),
        );
        assert_eq!(bad["data"]["failedStepIndex"], 1, "{bad}");
        assert_eq!(bad["data"]["completedSteps"], 0);
        assert!(!c.log(pid).contains("SCRIPT: started"));
        let steps = json!([click,{"type":"wait","durationMs":250},{"type":"key","key":"RIGHT","durationMs":500},drag]);
        let data = c.ok("play_sequence", json!({"processId":pid,"steps":steps}));
        assert_eq!(data["completedSteps"], 4);
        poll(|| c.log(pid).contains("player=240 block=320,200"));
        poll(|| scene(&c.shot(pid), true));
        if run == 0 {
            let hold = c.start_call(
                "key",
                json!({"processId":pid,"key":"RIGHT","durationMs":5000}),
            );
            poll(|| c.log(pid).matches("right down").count() == 2);
            c.send(json!({"method":"notifications/cancelled","params":{"requestId":hold,"reason":"test"}}));
            let start = Instant::now();
            poll(|| c.log(pid).matches("right up").count() == 2);
            assert!(start.elapsed() < Duration::from_secs(2));
            let mv = c.start_call(
                "drag",
                json!({"processId":pid,"from":drag["to"],"to":drag["from"],"durationMs":500}),
            );
            poll(|| c.log(pid).matches("drag begin").count() == 2);
            let tap = c.start_call("key", json!({"processId":pid,"key":"RIGHT"}));
            assert_eq!(c.finish(mv)["success"], true);
            assert_eq!(c.finish(tap)["success"], true);
            let log = c.log(pid);
            assert!(
                log.split_once("player=280 block=120,200")
                    .is_some_and(|(_, s)| s.contains("right down")),
                "{log}"
            );
            c.ok(
                "click",
                json!({"processId":pid,"x":click["x"],"y":click["y"]}),
            );
        } else {
            let pending=c.start_call("play_sequence",json!({"processId":pid,"steps":[{"type":"wait","durationMs":50},{"type":"drag","from":drag["to"],"to":drag["from"],"durationMs":5000},{"type":"key","key":"RIGHT"}]}));
            poll(|| c.log(pid).matches("drag begin").count() == 2);
            let (other, screen) = x11rb::connect(None).unwrap();
            let root = other.setup().roots[screen].root;
            let id = other.generate_id().unwrap();
            let opts = CreateWindowAux::new().override_redirect(1).event_mask(
                EventMask::KEY_PRESS
                    | EventMask::KEY_RELEASE
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE,
            );
            other
                .create_window(
                    COPY_FROM_PARENT as u8,
                    id,
                    root,
                    0,
                    0,
                    8,
                    8,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    COPY_FROM_PARENT,
                    &opts,
                )
                .unwrap()
                .check()
                .unwrap();
            other.map_window(id).unwrap().check().unwrap();
            other
                .set_input_focus(InputFocus::PARENT, id, CURRENT_TIME)
                .unwrap()
                .check()
                .unwrap();
            let v = c.finish(pending);
            assert_eq!(v["data"]["completedSteps"], 1, "{v}");
            assert_eq!(v["data"]["failedStepIndex"], 1);
            assert!(v["error"]["message"].as_str().unwrap().contains("focus"));
            assert_eq!(
                u16::from(other.query_pointer(root).unwrap().reply().unwrap().mask) & 0x1f00,
                0
            );
            assert!(other.poll_for_event().unwrap().is_none());
            assert_eq!(c.log(pid).matches("right down").count(), 1);
        }
        c.game_stopped(pid);
    }
}

//! Local X11 only. Events go directly to the game owner, never to global keyboard/button input.
use crate::play::{Point, Step, keysym};
use anyhow::{Context, Result, bail, ensure};
use std::{
    thread,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use x11rb::{
    CURRENT_TIME, NONE,
    connection::Connection,
    protocol::{
        Event,
        res::{ClientIdMask, ClientIdSpec, ConnectionExt as _},
        xproto::*,
    },
    rust_connection::RustConnection,
};

struct GameWindow<'a> {
    conn: RustConnection,
    root: Window,
    id: Window,
    pid: u32,
    stop: &'a CancellationToken,
}
impl<'a> GameWindow<'a> {
    fn open(pid: u32, stop: &'a CancellationToken) -> Result<Self> {
        ensure!(!stop.is_cancelled(), "Game stopped");
        let (conn, screen) =
            x11rb::connect(None).context("Game control requires a local X11 display")?;
        let root = conn.setup().roots[screen].root;
        let version = conn.res_query_version(1, 2)?.reply()?;
        ensure!(
            (version.server_major, version.server_minor) >= (1, 2),
            "X-Resource 1.2 is required for PID verification"
        );
        let stack = conn
            .intern_atom(false, b"_NET_CLIENT_LIST_STACKING")?
            .reply()?
            .atom;
        let prop = conn
            .get_property(false, root, stack, AtomEnum::WINDOW, 0, 16384)?
            .reply()?;
        let mut ids: Vec<_> = prop.value32().map(Iterator::collect).unwrap_or_default();
        if ids.is_empty() {
            ids = conn.query_tree(root)?.reply()?.children;
        }
        for id in ids.into_iter().rev() {
            if owner(&conn, id, pid).is_ok()
                && conn
                    .get_window_attributes(id)?
                    .reply()
                    .is_ok_and(|a| a.map_state == MapState::VIEWABLE)
            {
                return Ok(Self {
                    conn,
                    root,
                    id,
                    pid,
                    stop,
                });
            }
        }
        bail!("No visible X11 game window with verified PID {pid}")
    }
    // Never wait for timers, encode images or talk to other processes while the X server is grabbed.
    fn atomic<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.conn.grab_server()?.check()?;
        let result = owner(&self.conn, self.id, self.pid).and_then(|_| f());
        self.conn.ungrab_server()?.check()?;
        result
    }
    fn focus(&self) -> Result<()> {
        ensure!(!self.stop.is_cancelled(), "Game stopped");
        ensure!(
            self.conn.get_input_focus()?.reply()?.focus == self.id,
            "Game window is not focused"
        );
        while let Some(e) = self.conn.poll_for_event()? {
            if matches!(
                e,
                Event::FocusOut(_) | Event::UnmapNotify(_) | Event::DestroyNotify(_)
            ) {
                bail!("Game window lost focus or closed");
            }
        }
        ensure!(
            self.conn.get_window_attributes(self.id)?.reply()?.map_state == MapState::VIEWABLE,
            "Game window is not visible"
        );
        Ok(())
    }
    fn point(&self, p: Point) -> Result<()> {
        let g = self.conn.get_geometry(self.id)?.reply()?;
        ensure!(
            p.x >= 0 && p.y >= 0 && (p.x as u16) < g.width && (p.y as u16) < g.height,
            "Point ({}, {}) outside {}x{} game window",
            p.x,
            p.y,
            g.width,
            g.height
        );
        let pos = self
            .conn
            .translate_coordinates(self.id, self.root, 0, 0)?
            .reply()?;
        let screen = self.conn.get_geometry(self.root)?.reply()?;
        ensure!(
            pos.dst_x >= 0
                && pos.dst_y >= 0
                && pos.dst_x as i32 + g.width as i32 <= screen.width as i32
                && pos.dst_y as i32 + g.height as i32 <= screen.height as i32,
            "Move the entire game on screen"
        );
        let mut window = self.root;
        loop {
            let hit = self
                .conn
                .translate_coordinates(self.id, window, p.x, p.y)?
                .reply()?;
            if window == self.id {
                ensure!(hit.child == NONE, "Game point covered by child window");
                break;
            }
            ensure!(
                hit.same_screen && hit.child != NONE,
                "Game point is covered or off-screen"
            );
            window = hit.child;
        }
        Ok(())
    }
    fn move_to(&self, p: Point) -> Result<()> {
        self.point(p)?;
        ensure!(
            u16::from(self.conn.query_pointer(self.id)?.reply()?.mask) & 0x1f00 == 0,
            "A physical pointer button is already held"
        );
        let grab = self
            .conn
            .grab_pointer(
                false,
                self.id,
                EventMask::NO_EVENT,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                NONE,
                NONE,
                CURRENT_TIME,
            )?
            .reply()?;
        ensure!(
            grab.status == GrabStatus::SUCCESS,
            "Cannot safely target the game pointer"
        );
        let result = (|| -> Result<()> {
            self.conn
                .warp_pointer(NONE, self.id, 0, 0, 0, 0, p.x, p.y)?
                .check()?;
            let after = self.conn.query_pointer(self.id)?.reply()?;
            ensure!(
                (after.win_x, after.win_y) == (p.x, p.y),
                "Display refused game-relative pointer movement"
            );
            Ok(())
        })();
        self.conn.ungrab_pointer(CURRENT_TIME)?.check()?;
        result
    }
    fn keycode(&self, key: &str) -> Result<u8> {
        let symbol = keysym(key).context("Invalid key")?;
        let first = self.conn.setup().min_keycode;
        let codes = self
            .conn
            .get_keyboard_mapping(first, self.conn.setup().max_keycode - first + 1)?
            .reply()?;
        let index = codes
            .keysyms
            .chunks(codes.keysyms_per_keycode as usize)
            .position(|row| row.contains(&symbol))
            .context("Key unavailable in this X keymap")?;
        Ok(first + index as u8)
    }
    fn send(&self, key: Option<u8>, p: Point, down: bool) -> Result<()> {
        let xy = self
            .conn
            .translate_coordinates(self.id, self.root, p.x, p.y)?
            .reply()?;
        // Key and button events have identical wire layouts. No propagation or event mask:
        // only the connection owning this window can receive the event.
        let response_type = match (key, down) {
            (Some(_), true) => KEY_PRESS_EVENT,
            (Some(_), false) => KEY_RELEASE_EVENT,
            (None, true) => BUTTON_PRESS_EVENT,
            (None, false) => BUTTON_RELEASE_EVENT,
        };
        let e = KeyPressEvent {
            response_type,
            detail: key.unwrap_or(1),
            sequence: 0,
            time: CURRENT_TIME,
            root: self.root,
            event: self.id,
            child: NONE,
            root_x: xy.dst_x,
            root_y: xy.dst_y,
            event_x: p.x,
            event_y: p.y,
            state: if key.is_none() && !down {
                KeyButMask::BUTTON1
            } else {
                KeyButMask::default()
            },
            same_screen: true,
        };
        self.conn
            .send_event(false, self.id, EventMask::NO_EVENT, e)?
            .check()?;
        Ok(())
    }
}
fn owner(c: &RustConnection, id: Window, pid: u32) -> Result<()> {
    let spec = ClientIdSpec {
        client: id,
        mask: ClientIdMask::LOCAL_CLIENT_PID,
    };
    let ids = c.res_query_client_ids(&[spec])?.reply()?.ids;
    ensure!(
        ids.len() == 1 && ids[0].value == [pid],
        "Cannot verify X11 window ownership"
    );
    Ok(())
}
pub fn screenshot(pid: u32, stop: &CancellationToken) -> Result<Vec<u8>> {
    let game = GameWindow::open(pid, stop)?;
    let c = &game.conn;
    let (g, image) = game.atomic(|| {
        ensure!(!stop.is_cancelled(), "Game stopped");
        let g = c.get_geometry(game.id)?.reply()?;
        ensure!(
            u32::from(g.width) * u32::from(g.height) <= 16_777_216,
            "Game window too large"
        );
        let image = c
            .get_image(
                ImageFormat::Z_PIXMAP,
                game.id,
                0,
                0,
                g.width,
                g.height,
                u32::MAX,
            )?
            .reply()?;
        Ok((g, image))
    })?;
    let visual = c
        .setup()
        .roots
        .iter()
        .flat_map(|s| &s.allowed_depths)
        .flat_map(|d| &d.visuals)
        .find(|v| v.visual_id == image.visual)
        .context("Unknown X11 visual")?;
    ensure!(
        visual.red_mask == 0xff0000
            && visual.green_mask == 0xff00
            && visual.blue_mask == 0xff
            && image.data.len() == g.width as usize * g.height as usize * 4,
        "Expected 32-bit X11 RGB pixels"
    );
    let lsb = c.setup().image_byte_order == ImageOrder::LSB_FIRST;
    let mut rgb = Vec::with_capacity(image.data.len() / 4 * 3);
    for px in image.data.chunks_exact(4) {
        if lsb {
            rgb.extend([px[2], px[1], px[0]]);
        } else {
            rgb.extend_from_slice(&px[1..]);
        }
    }
    let mut bytes = vec![];
    let mut encoder = png::Encoder::new(&mut bytes, g.width.into(), g.height.into());
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.write_header()?.write_image_data(&rgb)?;
    Ok(bytes)
}
struct Player<'a> {
    game: GameWindow<'a>,
    cancel: &'a CancellationToken,
    deadline: Instant,
}
impl Player<'_> {
    fn checked<T>(&self, action: impl FnOnce() -> Result<T>) -> Result<T> {
        self.game.atomic(|| {
            ensure!(!self.cancel.is_cancelled(), "Input cancelled");
            ensure!(Instant::now() < self.deadline, "Game input timed out");
            self.game.focus()?;
            action()
        })
    }
    fn wait(&self, ms: u32, position: &mut Point, to: Option<Point>) -> Result<()> {
        let start = Instant::now();
        let duration = Duration::from_millis(ms.into());
        let from = *position;
        loop {
            thread::sleep(
                duration
                    .saturating_sub(start.elapsed())
                    .min(Duration::from_millis(16)),
            );
            let done = self.checked(|| {
                let t = (start.elapsed().as_secs_f64() / duration.as_secs_f64()).min(1.);
                if let Some(to) = to {
                    let lerp =
                        |a: i16, b: i16| (a as f64 + (b as f64 - a as f64) * t).round() as i16;
                    let p = Point {
                        x: lerp(from.x, to.x),
                        y: lerp(from.y, to.y),
                    };
                    self.game.move_to(p)?;
                    *position = p;
                }
                Ok(t >= 1.)
            })?;
            if done {
                return Ok(());
            }
        }
    }
    fn step(&self, s: &Step, position: &mut Point) -> Result<()> {
        if matches!(s, Step::Wait { .. }) {
            return self.wait(s.duration(), position, None);
        }
        let key = self.checked(|| {
            let key = match s {
                Step::Key { key, .. } => Some(self.game.keycode(key)?),
                Step::Click { x, y } => {
                    *position = Point { x: *x, y: *y };
                    None
                }
                Step::Drag { from, .. } => {
                    *position = *from;
                    None
                }
                Step::Wait { .. } => unreachable!(),
            };
            if key.is_none() {
                self.game.move_to(*position)?;
            }
            self.game.send(key, *position, true)?;
            Ok(key)
        })?;
        let to = if let Step::Drag { to, .. } = s {
            Some(*to)
        } else {
            None
        };
        let held = self.wait(s.duration(), position, to);
        // Always release, even on cancellation or focus loss. Check ownership, not current focus.
        self.game.atomic(|| self.game.send(key, *position, false))?;
        held?;
        self.wait(35, position, None)
    }
}
pub fn play(
    pid: u32,
    steps: &[Step],
    stop: &CancellationToken,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<usize, (usize, usize, anyhow::Error)> {
    let mut completed = 0;
    let mut index = 0;
    let result = (|| -> Result<()> {
        let game = GameWindow::open(pid, stop)?;
        game.conn
            .change_window_attributes(
                game.id,
                &ChangeWindowAttributesAux::new()
                    .event_mask(EventMask::FOCUS_CHANGE | EventMask::STRUCTURE_NOTIFY),
            )?
            .check()?;
        let player = Player {
            game,
            cancel,
            deadline,
        };
        for (i, s) in steps.iter().enumerate() {
            index = i;
            player.checked(|| match s {
                Step::Click { x, y } => player.game.point(Point { x: *x, y: *y }),
                Step::Key { key, .. } => player.game.keycode(key).map(|_| ()),
                Step::Drag { from, to, .. } => {
                    player.game.point(*from)?;
                    player.game.point(*to)
                }
                Step::Wait { .. } => Ok(()),
            })?;
        }
        let mut pos = Point { x: 0, y: 0 };
        for (i, s) in steps.iter().enumerate() {
            index = i;
            player.step(s, &mut pos)?;
            completed += 1;
        }
        Ok(())
    })();
    result.map(|_| completed).map_err(|e| (completed, index, e))
}

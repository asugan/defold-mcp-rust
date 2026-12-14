use crate::{
    V, failure,
    game::{Games, unknown},
    json, success,
};
use anyhow::{Context, Result, ensure};
use schemars::JsonSchema;
use serde::Deserialize;
use std::{
    num::NonZeroU32,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(deny_unknown_fields)]
pub struct Point {
    #[schemars(range(min = 0))]
    pub x: i16,
    #[schemars(range(min = 0))]
    pub y: i16,
}
fn tap() -> u32 {
    60
}
#[derive(Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Step {
    Click {
        #[schemars(range(min = 0))]
        x: i16,
        #[schemars(range(min = 0))]
        y: i16,
    },
    Key {
        key: String,
        #[serde(default = "tap")]
        #[schemars(range(min = 1, max = 10000))]
        duration_ms: u32,
    },
    Drag {
        from: Point,
        to: Point,
        #[schemars(range(min = 1, max = 10000))]
        duration_ms: u32,
    },
    Wait {
        #[schemars(range(min = 1, max = 10000))]
        duration_ms: u32,
    },
}
impl Step {
    pub fn duration(&self) -> u32 {
        match self {
            Self::Click { .. } => 60,
            Self::Key { duration_ms, .. }
            | Self::Drag { duration_ms, .. }
            | Self::Wait { duration_ms } => *duration_ms,
        }
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            (1..=10000).contains(&self.duration()),
            "durationMs must be 1–10000"
        );
        match self {
            Self::Key { key, .. } => {
                keysym(key).context("Unknown key")?;
            }
            Self::Click { x, y } => ensure!(*x >= 0 && *y >= 0, "Negative point"),
            Self::Drag { from, to, .. } => ensure!(
                [from.x, from.y, to.x, to.y].iter().all(|n| *n >= 0),
                "Negative point"
            ),
            Self::Wait { .. } => {}
        }
        Ok(())
    }
}
pub fn keysym(name: &str) -> Option<u32> {
    Some(match name {
        "LEFT" => 0xff51,
        "UP" => 0xff52,
        "RIGHT" => 0xff53,
        "DOWN" => 0xff54,
        "SPACE" => 32,
        "ENTER" => 0xff0d,
        "ESCAPE" => 0xff1b,
        "TAB" => 0xff09,
        "BACKSPACE" => 0xff08,
        "DELETE" => 0xffff,
        "HOME" => 0xff50,
        "END" => 0xff57,
        "PAGE_UP" => 0xff55,
        "PAGE_DOWN" => 0xff56,
        s if s.len() == 1
            && (s.as_bytes()[0].is_ascii_uppercase() || s.as_bytes()[0].is_ascii_digit()) =>
        {
            s.as_bytes()[0].to_ascii_lowercase() as u32
        }
        s => {
            let n = s.strip_prefix('F')?.parse::<u32>().ok()?;
            if !(1..=12).contains(&n) || s != format!("F{n}") {
                return None;
            }
            0xffbd + n
        }
    })
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Sequence {
    process_id: NonZeroU32,
    #[schemars(length(min = 1, max = 64))]
    steps: Vec<Step>,
}
macro_rules! single {
    ($name:ident {$($(#[$attr:meta])* $field:ident:$ty:ty),*})=>{
        #[derive(Deserialize,JsonSchema)]
        #[serde(rename_all="camelCase",deny_unknown_fields)]
        pub struct $name{process_id:NonZeroU32,$($(#[$attr])* $field:$ty),*}
        impl From<$name> for Sequence {fn from(a:$name)->Self{Self{process_id:a.process_id,steps:vec![Step::$name{$($field:a.$field),*}]}}}
    }
}
single!(Click {
    #[schemars(range(min = 0))]
    x: i16,
    #[schemars(range(min = 0))]
    y: i16
});
single!(Key {
    key: String,
    #[serde(default = "tap")]
    #[schemars(range(min = 1, max = 10000))]
    duration_ms: u32
});
single!(Drag {
    from: Point,
    to: Point,
    #[schemars(range(min = 1, max = 10000))]
    duration_ms: u32
});
pub fn failed(done: usize, index: usize, elapsed: u128, reason: String) -> V {
    let mut v = failure("PLAY_FAILED", &reason);
    v["data"] =
        json!({"completedSteps":done,"failedStepIndex":index,"elapsedMs":elapsed,"reason":reason});
    v
}
impl Games {
    pub async fn screenshot(&self, id: NonZeroU32) -> Result<Vec<u8>> {
        let game = self
            .live(id.get())
            .context("Expected a running game started by defold_run.")?;
        #[cfg(target_os = "linux")]
        {
            tokio::task::spawn_blocking(move || crate::x11::screenshot(id.get(), &game.stop))
                .await?
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = game;
            anyhow::bail!("Screenshot requires Linux X11")
        }
    }
    pub async fn play(&self, a: Sequence, cancel: CancellationToken) -> V {
        let start = Instant::now();
        let elapsed = || start.elapsed().as_millis();
        let pid = a.process_id.get();
        if !(1..=64).contains(&a.steps.len()) {
            return failed(0, 0, elapsed(), "Expected 1–64 steps".into());
        }
        let mut total = 0;
        for (i, step) in a.steps.iter().enumerate() {
            if let Err(e) = step.validate() {
                return failed(0, i, elapsed(), e.to_string());
            }
            total += step.duration();
            if total > 30000 {
                return failed(0, i, elapsed(), "Sequence exceeds 30000 ms.".into());
            }
        }
        let Some(game) = self.live(pid) else {
            return unknown(pid);
        };
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (game, cancel);
            failed(0, 0, elapsed(), "Input requires Linux X11".into())
        }
        #[cfg(target_os = "linux")]
        {
            let deadline = start + Duration::from_secs(40);
            let guard = tokio::select! {
                lock=game.input.clone().lock_owned()=>lock,
                _=cancel.cancelled()=>return failed(0,0,elapsed(),"Input cancelled".into()),
                _=game.stop.cancelled()=>return unknown(pid),
                _=tokio::time::sleep_until(deadline.into())=>return failed(0,0,elapsed(),"Input timed out".into()),
            };
            // If rmcp drops the future, the worker must still release its held input before unlocking.
            let worker = cancel.child_token();
            let _cancel_on_drop = worker.clone().drop_guard();
            let result = tokio::task::spawn_blocking(move || {
                let _guard = guard;
                crate::x11::play(pid, &a.steps, &game.stop, &worker, deadline)
            })
            .await;
            match result {
                Ok(Ok(done)) => {
                    success(json!({"processId":pid,"completedSteps":done,"elapsedMs":elapsed()}))
                }
                Ok(Err((done, index, e))) => failed(done, index, elapsed(), e.to_string()),
                Err(e) => failed(0, 0, elapsed(), e.to_string()),
            }
        }
    }
}

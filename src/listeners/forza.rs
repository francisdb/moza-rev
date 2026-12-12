// Forza "Data Out" listener - works for Forza Motorsport 7, Forza
// Horizon 4, and Forza Horizon 5. Only the shared 20-byte header is
// decoded here (`is_race_on` + RPM / max RPM / idle RPM); that prefix
// is stable across every Forza variant (Forza Horizon 6 included). The
// game sends max/idle RPM, but the rev limiter sits below the max, so the
// top of the LED bar follows the highest RPM actually reached (`Limiter`).

use std::net::UdpSocket;
use std::sync::mpsc;
use std::thread;

use log::{debug, error, info};

use crate::forza;
use crate::listeners::{EngineState, GameId, Update};

const GAME: GameId = GameId::Forza;

pub fn spawn(port: u16, tx: mpsc::Sender<Update>) -> bool {
    let bind_addr = format!("0.0.0.0:{port}");
    let socket = match UdpSocket::bind(&bind_addr) {
        Ok(s) => s,
        Err(e) => {
            error!("bind {bind_addr}: {e}");
            return false;
        }
    };
    info!(
        "listening for {} telemetry on udp://{bind_addr}",
        GAME.name()
    );
    thread::Builder::new()
        .name(format!("listener-{}", GAME.label()))
        .spawn(move || run(socket, tx))
        .expect("failed to spawn listener thread");
    true
}

fn run(socket: UdpSocket, tx: mpsc::Sender<Update>) {
    let mut buf = vec![0u8; 1024];
    let mut limiter = Limiter::default();
    loop {
        let n = match socket.recv(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                error!("recv: {e}");
                continue;
            }
        };
        let Some(engine) = parse(&buf[..n], &mut limiter) else {
            continue;
        };
        if tx.send(Update { game: GAME, engine }).is_err() {
            return;
        }
    }
}

/// Forza's `engine_max_rpm` is the top of the tachometer, not where the
/// rev limiter cuts in: in Forza Horizon 6 the limiter sits a few percent
/// below it, so the bar never filled and the rev-limit flash never fired.
/// Track the highest RPM each car actually reaches and use that as the
/// top of the bar, never below `FLOOR` of the game's value (so a gentle
/// first pull doesn't make the bar look full) and never above it.
/// A car is identified by its (max, idle) pair; a change resets the peak.
///
/// Only RPM that looks like the limiter counts towards the peak: held for
/// `HOLD` consecutive packets (the minimum of the window), at nearly full
/// throttle, with no gear change in the window. Over-revs such as the
/// downshift blip (off-throttle, right after a gear change) or a stale
/// sample while the next car loads would otherwise set the top above the
/// real limiter, and that car's bar would never fill or flash again.
#[derive(Debug, Default)]
struct Limiter {
    car: (i32, i32),
    peak: i32,
    recent: [i32; Self::HOLD],
    filled: usize,
    gear: Option<u8>,
}

impl Limiter {
    const FLOOR: f32 = 0.85;
    /// ~100 ms at Forza's 60 Hz Data Out rate; the limiter holds far longer.
    const HOLD: usize = 6;
    /// Accelerator (0..=255) at or above this counts as floored (~90 %).
    const FULL_THROTTLE: u8 = 230;

    /// `inputs` is `(accel, gear)` when the packet carries them.
    fn redline(&mut self, max: i32, idle: i32, rpm: i32, inputs: Option<(u8, u8)>) -> i32 {
        if self.car != (max, idle) {
            if self.car != (0, 0) {
                info!(
                    "Forza car changed: max {max} idle {idle} (previous car max {} peak {})",
                    self.car.0, self.peak
                );
            }
            self.car = (max, idle);
            self.peak = 0;
            self.filled = 0;
        }
        let candidate = match inputs {
            Some((accel, gear)) => {
                let shifted = self.gear.is_some_and(|g| g != gear);
                self.gear = Some(gear);
                accel >= Self::FULL_THROTTLE && !shifted
            }
            None => true,
        };
        if candidate {
            self.recent[self.filled % Self::HOLD] = rpm.min(max);
            self.filled += 1;
        } else {
            self.filled = 0;
        }
        if self.filled >= Self::HOLD {
            let held = *self.recent.iter().min().unwrap_or(&0);
            if held > self.peak {
                debug!("Forza peak {held} (max {max})");
                self.peak = held;
            }
        }
        let floor = (max as f32 * Self::FLOOR) as i32;
        self.peak.max(floor).max(idle + 1)
    }
}

fn parse(buf: &[u8], limiter: &mut Limiter) -> Option<EngineState> {
    let h = forza::Header::from_bytes(buf)?;
    // Skip menu / paused frames where the engine isn't running.
    if !h.is_race_on() {
        return None;
    }
    let max = h.redline_rpm();
    let idle = h.idle_rpm();
    // Defensive guard: if the game hasn't initialised the engine fully
    // yet, redline can be 0.
    if max <= idle.max(1) {
        return None;
    }
    let rpm = h.rpm();
    Some(EngineState {
        rpm,
        rpm_redline: limiter.redline(max, idle, rpm, forza::inputs(buf)),
        rpm_idle: idle,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLOORED: Option<(u8, u8)> = Some((255, 3));

    fn feed(l: &mut Limiter, max: i32, idle: i32, rpm: i32, n: usize) -> i32 {
        feed_with(l, max, idle, rpm, FLOORED, n)
    }

    fn feed_with(
        l: &mut Limiter,
        max: i32,
        idle: i32,
        rpm: i32,
        inputs: Option<(u8, u8)>,
        n: usize,
    ) -> i32 {
        (0..n)
            .map(|_| l.redline(max, idle, rpm, inputs))
            .last()
            .unwrap()
    }

    #[test]
    fn redline_follows_observed_limiter() {
        let mut l = Limiter::default();
        // Before the limiter is reached the floor applies (85% of 8000).
        assert_eq!(l.redline(8000, 800, 3000, FLOORED), 6800);
        // Limiter holds at ~7500: that becomes the top of the bar.
        assert_eq!(feed(&mut l, 8000, 800, 7500, Limiter::HOLD), 7500);
        assert_eq!(l.redline(8000, 800, 4000, FLOORED), 7500);
    }

    #[test]
    fn redline_never_exceeds_game_max_and_resets_per_car() {
        let mut l = Limiter::default();
        assert_eq!(feed(&mut l, 8000, 800, 9000, Limiter::HOLD), 8000);
        // Different car: peak starts over.
        assert_eq!(l.redline(6000, 700, 2000, FLOORED), 5100);
    }

    #[test]
    fn short_spike_does_not_raise_the_top() {
        let mut l = Limiter::default();
        feed(&mut l, 8000, 800, 4000, Limiter::HOLD);
        // A few packets of over-rev (e.g. a downshift) are ignored...
        feed(&mut l, 8000, 800, 8000, Limiter::HOLD - 1);
        // ...so the real limiter at 7500 still becomes the top.
        assert_eq!(feed(&mut l, 8000, 800, 7500, Limiter::HOLD), 7500);
    }

    #[test]
    fn spike_right_after_car_change_is_ignored() {
        let mut l = Limiter::default();
        feed(&mut l, 8000, 800, 7500, Limiter::HOLD);
        // New car, first packets still carry a high RPM.
        feed(&mut l, 7000, 900, 7000, 2);
        assert_eq!(feed(&mut l, 7000, 900, 6600, Limiter::HOLD), 6600);
    }

    #[test]
    fn downshift_over_rev_is_ignored() {
        let mut l = Limiter::default();
        // Limiter at 7500 in 3rd, floored.
        assert_eq!(feed(&mut l, 8000, 800, 7500, Limiter::HOLD), 7500);
        // Downshift to 2nd off-throttle: RPM sits at 8000 for a long time.
        feed_with(&mut l, 8000, 800, 8000, Some((0, 2)), 30);
        // Floored again right after the shift, still over-revving.
        feed_with(&mut l, 8000, 800, 8000, Some((255, 2)), 1);
        // The top stays at the real limiter.
        assert_eq!(feed_with(&mut l, 8000, 800, 7500, Some((255, 2)), 1), 7500);
    }

    #[test]
    fn gear_change_restarts_the_hold_window() {
        let mut l = Limiter::default();
        feed_with(&mut l, 8000, 800, 7900, Some((255, 2)), Limiter::HOLD - 1);
        feed_with(&mut l, 8000, 800, 7900, Some((255, 3)), Limiter::HOLD - 1);
        assert_eq!(l.redline(8000, 800, 4000, FLOORED), 6800);
    }

    #[test]
    fn horizon_inputs_offsets() {
        let mut buf = vec![0u8; 324];
        buf[315] = 200;
        buf[319] = 4;
        assert_eq!(forza::inputs(&buf), Some((200, 4)));
        assert_eq!(forza::inputs(&buf[..232]), None);
    }
}

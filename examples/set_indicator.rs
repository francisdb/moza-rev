// Write the ES "RPM Indicator Mode" via several group/device combos and read back.
// usage: set_indicator <mode 1|2|3>
use moza_rev::moza::{self, GROUP_WHEEL_READ, Moza, Protocol};
use std::{env, thread, time::Duration};
fn read(m: &mut Moza) -> String {
    match m.read_setting(GROUP_WHEEL_READ, &[0x04], 1, Duration::from_millis(800)) {
        Ok(Some(v)) => format!("{:?}", v),
        other => format!("no answer ({:?})", other.err()),
    }
}
fn main() {
    let mode: u8 = env::args().nth(1).and_then(|v| v.parse().ok()).unwrap_or(1);
    let path = moza::find_wheelbase().expect("no wheelbase");
    let mut m = Moza::open(&path, Protocol::Legacy).expect("open");
    thread::sleep(Duration::from_millis(300));
    println!("before: {}", read(&mut m));
    for (g, d) in [(0x3Fu8, 0x13u8), (0x3F, 0x17)] {
        m.write_raw(g, d, &[0x04], &[mode]).expect("write");
        thread::sleep(Duration::from_millis(300));
        println!("after write group {g:#04x} dev {d:#04x}: {}", read(&mut m));
    }
}

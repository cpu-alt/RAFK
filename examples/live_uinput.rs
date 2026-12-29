//! Live check of the kernel keyboard (needs root): what RAFK presses comes out of /dev/input.

#[cfg(target_os = "linux")]
fn main() {
    use std::io::Read;
    let keyboard = rafk::sys::Uinput::open().expect("/dev/uinput");
    let devices = std::fs::read_to_string("/proc/bus/input/devices").unwrap();
    let ours = devices.split("\n\n").find(|d| d.contains("Name=\"RAFK keyboard\"")).expect("not plugged in");
    let event = ours.split_whitespace().find(|w| w.starts_with("event")).unwrap();
    let mut device = std::fs::File::open(format!("/dev/input/{event}")).unwrap();
    std::thread::spawn(|| {
        rafk::sleep(20.0); // a read that never ends is a failure
        std::process::exit(1);
    });
    keyboard.key(57, true).unwrap();
    keyboard.key(57, false).unwrap();
    let mut got = Vec::new();
    while got.len() < 2 {
        let mut data = [0; 24];
        device.read_exact(&mut data).unwrap();
        if data[16] == 1 {
            got.push((data[18], data[20]));
        }
    }
    println!("{event} {got:?}");
    assert_eq!(got, [(57, 1), (57, 0)]);
}

#[cfg(not(target_os = "linux"))]
fn main() {}

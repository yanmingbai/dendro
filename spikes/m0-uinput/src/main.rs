// M0 spike: uinput devices (absolute pointer, relative pointer, keyboard).
// Reads commands from stdin, one per line:
//   abs <x> <y>      x,y in 0..32767 normalized absolute position
//   rel <dx> <dy>
//   down <btn>|up <btn>   btn: 1 = left, 3 = right
//   key <linux-code> <down|up>
//   sleep <ms>
// Prints one JSON line per command with a timestamp (ms since epoch) for correlation.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, Write};
use std::os::unix::io::AsRawFd;
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const EV_ABS: u16 = 3;
const SYN_REPORT: u16 = 0;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BUS_USB: u16 = 0x03;
const INPUT_PROP_POINTER: u32 = 0x00;

// ioctl numbers (linux/uinput.h)
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;
const UI_SET_ABSBIT: libc::c_ulong = 0x4004_5567;
const UI_SET_PROPBIT: libc::c_ulong = 0x4004_556e;
const UI_ABS_SETUP: libc::c_ulong = 0x401c_5504;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputAbsinfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    _pad: u16,
    absinfo: InputAbsinfo,
}

#[repr(C)]
struct InputEvent {
    tv_sec: libc::time_t,
    tv_usec: libc::suseconds_t,
    type_: u16,
    code: u16,
    value: i32,
}

fn parse_btn(s: &str) -> u16 {
    match s {
        "1" => BTN_LEFT,
        "3" => BTN_RIGHT,
        other => panic!("bad button {other}"),
    }
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

struct Dev {
    file: File,
    name: String,
}

impl Dev {
    fn create(name: &str, setup: impl FnOnce(&Dev)) -> Dev {
        let file = OpenOptions::new()
            .write(true)
            .open("/dev/uinput")
            .expect("/dev/uinput open");
        let dev = Dev { file, name: name.to_string() };
        setup(&dev);
        let fd = dev.file.as_raw_fd();
        let mut setup = UinputSetup {
            id: InputId {
                bustype: BUS_USB,
                vendor: 0x1,
                product: 0x1,
                version: 1,
            },
            name: [0u8; 80],
            ff_effects_max: 0,
        };
        let bytes = name.as_bytes();
        setup.name[..bytes.len()].copy_from_slice(bytes);
        let rc = unsafe { libc::ioctl(fd, UI_DEV_SETUP, &setup) };
        assert_eq!(rc, 0, "UI_DEV_SETUP failed for {name}");
        let rc = unsafe { libc::ioctl(fd, UI_DEV_CREATE) };
        assert_eq!(rc, 0, "UI_DEV_CREATE failed for {name}");
        dev
    }

    fn set_ev(&self, ev: u32) {
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), UI_SET_EVBIT, ev) };
        assert_eq!(rc, 0, "UI_SET_EVBIT {ev}");
    }

    fn set_key(&self, key: u32) {
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), UI_SET_KEYBIT, key) };
        assert_eq!(rc, 0, "UI_SET_KEYBIT {key}");
    }

    fn set_rel(&self, rel: u32) {
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), UI_SET_RELBIT, rel) };
        assert_eq!(rc, 0, "UI_SET_RELBIT {rel}");
    }

    fn set_abs(&self, abs: u16, max: i32) {
        let fs = self.file.as_raw_fd();
        let rc = unsafe { libc::ioctl(fs, UI_SET_ABSBIT, abs as u32) };
        assert_eq!(rc, 0, "UI_SET_ABSBIT {abs}");
        let setup = UinputAbsSetup {
            code: abs,
            _pad: 0,
            absinfo: InputAbsinfo {
                value: 0,
                minimum: 0,
                maximum: max,
                fuzz: 0,
                flat: 0,
                resolution: 0,
            },
        };
        let rc = unsafe { libc::ioctl(fs, UI_ABS_SETUP, &setup) };
        assert_eq!(rc, 0, "UI_ABS_SETUP {abs}");
    }

    fn set_prop(&self, prop: u32) {
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), UI_SET_PROPBIT, prop) };
        assert_eq!(rc, 0, "UI_SET_PROPBIT {prop}");
    }

    fn emit(&self, events: &[(u16, u16, i32)]) {
        let mut list = Vec::with_capacity(events.len() + 1);
        for &(t, c, v) in events {
            list.push(InputEvent {
                tv_sec: 0,
                tv_usec: 0,
                type_: t,
                code: c,
                value: v,
            });
        }
        list.push(InputEvent {
            tv_sec: 0,
            tv_usec: 0,
            type_: EV_SYN,
            code: SYN_REPORT,
            value: 0,
        });
        let bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(
                list.as_ptr() as *const u8,
                list.len() * std::mem::size_of::<InputEvent>(),
            )
        };
        let fd = self.file.as_raw_fd();
        let mut off = 0;
        while off < bytes.len() {
            let n = unsafe {
                libc::write(
                    fd,
                    bytes[off..].as_ptr() as *const libc::c_void,
                    bytes.len() - off,
                )
            };
            assert!(n > 0, "write input_event failed");
            off += n as usize;
        }
    }
}

impl Drop for Dev {
    fn drop(&mut self) {
        unsafe {
            libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY);
        }
        println!("device destroyed: {}", self.name);
    }
}

fn main() {
    let abs_ptr = Dev::create("dendro-m0-abs", |d| {
        d.set_ev(EV_SYN as u32);
        d.set_ev(EV_KEY as u32);
        d.set_ev(EV_ABS as u32);
        d.set_key(BTN_LEFT as u32);
        d.set_key(BTN_RIGHT as u32);
        d.set_prop(INPUT_PROP_POINTER);
        d.set_abs(ABS_X, 32767);
        d.set_abs(ABS_Y, 32767);
    });
    let rel_ptr = Dev::create("dendro-m0-rel", |d| {
        d.set_ev(EV_SYN as u32);
        d.set_ev(EV_KEY as u32);
        d.set_ev(EV_REL as u32);
        d.set_key(BTN_LEFT as u32);
        d.set_key(BTN_RIGHT as u32);
        d.set_rel(REL_X as u32);
        d.set_rel(REL_Y as u32);
    });
    let kbd = Dev::create("dendro-m0-kbd", |d| {
        d.set_ev(EV_SYN as u32);
        d.set_ev(EV_KEY as u32);
        for k in [
            1u32, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
            24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44,
            45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65,
            66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86,
            87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 102, 103, 104, 105, 106,
            107, 108, 109, 110, 111, 113, 114, 115, 116, 117, 118, 119, 120, 121, 122, 123, 124,
            125, 126, 127,
        ] {
            d.set_key(k);
        }
        d.set_key(28); // KEY_ENTER
        d.set_key(42); // KEY_LEFTSHIFT
        d.set_key(29); // KEY_LEFTCTRL
        d.set_key(56); // KEY_LEFTALT
        d.set_key(1); // KEY_ESC
        d.set_key(57); // KEY_SPACE
        d.set_key(14); // KEY_BACKSPACE
        d.set_key(15); // KEY_TAB
        d.set_key(BTN_LEFT as u32);
    });

    println!(
        "{{\"ts_ms\":{},\"ev\":\"devices_ready\",\"abs\":\"{}\",\"rel\":\"{}\",\"kbd\":\"{}\"}}",
        now_ms(),
        abs_ptr.name,
        rel_ptr.name,
        kbd.name
    );
    std::io::stdout().flush().ok();
    sleep(Duration::from_millis(600));

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim().to_string();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        let ts = now_ms();
        match parts.as_slice() {
            ["abs", x, y] => {
                let x: i32 = x.parse().expect("abs x");
                let y: i32 = y.parse().expect("abs y");
                abs_ptr.emit(&[(EV_ABS, ABS_X, x), (EV_ABS, ABS_Y, y)]);
                println!("{{\"ts_ms\":{ts},\"ev\":\"emitted\",\"cmd\":\"abs\",\"x\":{x},\"y\":{y}}}");
            }
            ["rel", dx, dy] => {
                let dx: i32 = dx.parse().expect("rel dx");
                let dy: i32 = dy.parse().expect("rel dy");
                rel_ptr.emit(&[(EV_REL, REL_X, dx), (EV_REL, REL_Y, dy)]);
                println!("{{\"ts_ms\":{ts},\"ev\":\"emitted\",\"cmd\":\"rel\",\"dx\":{dx},\"dy\":{dy}}}");
            }
            ["down", btn] => {
                let btn = parse_btn(btn);
                abs_ptr.emit(&[(EV_KEY, btn, 1)]);
                println!("{{\"ts_ms\":{ts},\"ev\":\"emitted\",\"cmd\":\"down\",\"button\":{btn}}}");
            }
            ["up", btn] => {
                let btn = parse_btn(btn);
                abs_ptr.emit(&[(EV_KEY, btn, 0)]);
                println!("{{\"ts_ms\":{ts},\"ev\":\"emitted\",\"cmd\":\"up\",\"button\":{btn}}}");
            }
            ["key", code, action] => {
                let code: u16 = code.parse().expect("key code");
                let value = match *action {
                    "down" => 1,
                    "up" => 0,
                    other => panic!("bad key action {other}"),
                };
                kbd.emit(&[(EV_KEY, code, value)]);
                println!("{{\"ts_ms\":{ts},\"ev\":\"emitted\",\"cmd\":\"key\",\"code\":{code},\"value\":{value}}}");
            }
            ["sleep", ms] => {
                let ms: u64 = ms.parse().expect("sleep ms");
                sleep(Duration::from_millis(ms));
                println!("{{\"ts_ms\":{ts},\"ev\":\"slept\",\"ms\":{ms}}}");
            }
            other => {
                eprintln!("unknown command: {other:?}");
            }
        }
        std::io::stdout().flush().ok();
    }
    println!("stdin closed, cleaning up");
}

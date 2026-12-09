//! Background thread that talks to the keyboard, so the UI never blocks.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use ak820::device::Connection;
use ak820::lighting::Lighting;
use ak820::profile::{self, KeyColors, Profile, Screen};
use ak820::protocol::SystemSettings;
use ak820::{actions, Error, Keyboard, Model};

use crate::i18n::t;
use crate::tray::Wake;

pub enum Op {
    Lighting(Lighting),
    KeyColors(KeyColors),
    Keymap(Profile),
    Clock,
    System(SystemSettings),
    Screen(Screen),
    Apply(Profile),
    Read(Profile),
    Demo(u64),
    Battery,
    #[cfg(target_os = "linux")]
    InstallUdev,
}

pub struct Job {
    pub title: String,
    pub op: Op,
    /// Saved as the state file if the job succeeds.
    pub new_state: Option<Profile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Searching,
    Wired(Model, u16),
    Receiver,
    Bluetooth,
    NotFound,
    Permission,
    Error(String),
}

pub enum Msg {
    Status(Status),
    Log {
        text: String,
        error: bool,
    },
    Progress(f32),
    /// Battery read through the receiver (periodic poll or the Read battery button) through the receiver, with the raw replies for diagnostics.
    BatteryPoll(BatteryPoll),
    Done {
        ok: bool,
        new_state: Option<Profile>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryPoll {
    /// The level the keyboard reported (1..=100), `None` when it answered 0 or nothing.
    pub level: Option<u8>,
    /// Charging, from a patched keyboard firmware that marks byte 5 of the battery reply with `C1` and
    /// sets byte 4 to 1 while the charger's CHRG pin is low (the keyboard's own charging light). False
    /// with stock firmware, which does not report it.
    pub charging: bool,
    /// Hex dump of the reply to the battery query (`20`), empty when there was none.
    pub battery: String,
    /// Hex dump of the reply to the device-info query (`02`), empty when there was none.
    pub info: String,
}

/// How often the battery is read while the receiver is connected.
const BATTERY_POLL: Duration = Duration::from_secs(60);

struct Worker {
    tx: Sender<Msg>,
    wake: Wake,
    last: Option<Status>,
    last_poll: Option<Instant>,
    last_logged: Option<BatteryPoll>,
}

pub fn spawn(rx: Receiver<Job>, tx: Sender<Msg>, wake: Wake) {
    std::thread::spawn(move || {
        let mut w = Worker { tx, wake, last: None, last_poll: None, last_logged: None };
        w.probe();
        loop {
            match rx.recv_timeout(Duration::from_millis(1500)) {
                Ok(job) => {
                    w.run(job);
                    w.probe();
                }
                Err(RecvTimeoutError::Timeout) => {
                    w.probe();
                    w.poll_battery();
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
}

fn hex(bytes: &Option<Vec<u8>>) -> String {
    bytes.as_ref().map_or(String::new(), |b| b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" "))
}

/// Read the battery level and the raw replies through the receiver.
fn read_battery(kb: &Keyboard) -> Result<BatteryPoll, Error> {
    let (battery, info) = kb.battery_raw()?;
    let level = battery.as_ref().and_then(|r| r.get(3).copied()).filter(|v| (1..=100).contains(v));
    let charging = battery.as_ref().is_some_and(|r| r.len() > 5 && r[5] == 0xC1 && r[4] == 1);
    Ok(BatteryPoll { level, charging, battery: hex(&battery), info: hex(&info) })
}

/// Append one reading to the battery log file (best effort).
fn append_battery_log(poll: &BatteryPoll) {
    let Some(path) = battery_log_path() else { return };
    let new = !path.exists();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        use std::io::Write;
        if new {
            let _ = writeln!(f, "time;level;battery reply (20);device info reply (02)");
        }
        let level = poll.level.map_or(String::from("-"), |v| v.to_string());
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(f, "{now};{level};{};{}", poll.battery, poll.info);
    }
}

/// Where every new combination of battery replies is appended, to see which bytes move as the
/// battery drains or charges: `%APPDATA%\ak820\battery-log.csv` on Windows.
pub fn battery_log_path() -> Option<std::path::PathBuf> {
    Some(dirs::config_dir()?.join("ak820").join("battery-log.csv"))
}

fn status_of(r: &Result<Keyboard, Error>) -> Status {
    match r {
        Ok(kb) => match kb.connection() {
            Connection::Wired => Status::Wired(kb.model(), kb.pid()),
            Connection::Receiver => Status::Receiver,
        },
        Err(Error::Permission(_)) => Status::Permission,
        Err(Error::NotFound(m)) if m.contains("Bluetooth") => Status::Bluetooth,
        Err(Error::NotFound(_)) => Status::NotFound,
        Err(e) => Status::Error(e.to_string()),
    }
}

impl Worker {
    fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
        (self.wake)();
    }

    fn log(&self, text: impl Into<String>) {
        self.send(Msg::Log { text: text.into(), error: false });
    }

    fn probe(&mut self) {
        let s = status_of(&Keyboard::open());
        if self.last.as_ref() != Some(&s) {
            if s == Status::Receiver {
                self.last_poll = None; // read the battery right after connecting
            }
            self.last = Some(s.clone());
            self.send(Msg::Status(s));
        }
    }

    /// Read the battery through the receiver every `BATTERY_POLL`, without touching the log
    /// or the busy state, and append new raw replies to the battery log file.
    fn poll_battery(&mut self) {
        if self.last != Some(Status::Receiver) || self.last_poll.is_some_and(|t| t.elapsed() < BATTERY_POLL) {
            return;
        }
        self.last_poll = Some(Instant::now());
        let Ok(kb) = Keyboard::open() else { return };
        let Ok(poll) = read_battery(&kb) else { return };
        if self.last_logged.as_ref() != Some(&poll) {
            append_battery_log(&poll);
            self.last_logged = Some(poll.clone());
        }
        self.send(Msg::BatteryPoll(poll));
    }

    fn run(&mut self, mut job: Job) {
        self.log(format!("{}…", job.title));
        let result = self.execute(&mut job);
        let ok = result.is_ok();
        match result {
            Ok(()) => {
                if let Some(state) = &job.new_state {
                    if let Err(e) = state.save(&profile::state_path()) {
                        self.send(Msg::Log {
                            text: format!("{}: {e}", t("Could not save the state", "Impossibile salvare lo stato")),
                            error: true,
                        });
                    }
                }
                self.log(format!("{}: {}", job.title, t("done", "fatto")));
            }
            Err(e) => self.send(Msg::Log { text: format!("{}: {e}", job.title), error: true }),
        }
        self.send(Msg::Progress(0.0));
        self.send(Msg::Done { ok, new_state: job.new_state.filter(|_| ok) });
    }

    fn execute(&self, job: &mut Job) -> Result<(), Error> {
        #[cfg(target_os = "linux")]
        if let Op::InstallUdev = job.op {
            return install_udev();
        }
        let kb = Keyboard::open()?;
        let progress = |i: usize, n: usize| self.send(Msg::Progress(i as f32 / n as f32));
        match &job.op {
            Op::Lighting(l) => kb.set_lighting(l),
            Op::KeyColors(c) => actions::send_key_colors(&kb, c),
            Op::Keymap(p) => actions::send_keymap(&kb, p),
            Op::Clock => kb.set_clock(&actions::now()),
            Op::System(s) => kb.set_system(s),
            Op::Screen(screen) => {
                let frames = actions::load_frames(&screen.image, screen.fit, screen.crop)?;
                actions::upload_frames(&kb, &frames, progress)
            }
            Op::Apply(p) => actions::apply(&kb, p, &mut |m| self.log(format!("  {m}")), &mut |i, n| progress(i, n)),
            Op::Read(current) => {
                let mut read_prof = kb.read_profile()?;
                read_prof.macros = current.macros.clone();
                let mut merged = current.clone();
                merged.merge(&read_prof);
                job.new_state = Some(merged);
                Ok(())
            }
            Op::Demo(secs) => {
                let secs = *secs;
                let grid = actions::key_grid(kb.model());
                let start = Instant::now();
                let total = Duration::from_secs(secs);
                while start.elapsed() < total {
                    let t = start.elapsed().as_secs_f32();
                    kb.live_frame(&actions::rainbow_frame(&grid, t))?;
                    self.send(Msg::Progress(t / secs as f32));
                }
                Ok(())
            }
            Op::Battery => {
                // Same reading as the periodic poll, so the level under the tabs updates too.
                let poll = read_battery(&kb)?;
                append_battery_log(&poll);
                self.send(Msg::BatteryPoll(poll));
                Ok(())
            }
            #[cfg(target_os = "linux")]
            Op::InstallUdev => unreachable!(),
        }
    }
}

/// Install the udev rule through polkit (asks for the password graphically).
#[cfg(target_os = "linux")]
fn install_udev() -> Result<(), Error> {
    const RULES: &str = include_str!("../../udev/70-ajazz-ak820.rules");
    let tmp = std::env::temp_dir().join("70-ajazz-ak820.rules");
    std::fs::write(&tmp, RULES)?;
    let status = std::process::Command::new("pkexec")
        .args([
            "sh",
            "-c",
            "install -m 0644 \"$1\" /etc/udev/rules.d/70-ajazz-ak820.rules && udevadm control --reload && udevadm trigger --subsystem-match=hidraw",
            "sh",
        ])
        .arg(&tmp)
        .status()
        .map_err(|e| Error::Unsupported(format!("pkexec not available ({e}): install the rule from a terminal")))?;
    let _ = std::fs::remove_file(&tmp);
    if !status.success() {
        return Err(Error::Unsupported("installation cancelled or failed".into()));
    }
    // Give udev a moment to apply the new permissions.
    std::thread::sleep(Duration::from_millis(800));
    Ok(())
}

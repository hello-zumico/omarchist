//! Brings an app's window forward when one of its notifications is
//! clicked. Omarchy's notification shell hands the click to the app (its
//! "default" action) and only focuses the window itself when the app has
//! no such action; apps that handle the click, such as Telegram opening
//! the chat, are then left behind other windows, and Omarchy blocks some
//! of them from raising themselves (`focus_on_activate = false`).
//!
//! A systemd user unit runs `omarchist notification-focus run`, which
//! watches the session bus with `busctl monitor --json` (JSON, so text in
//! a notification cannot pose as a bus message) for `Notify` calls to the
//! notification daemon, the ids it answers with, and its `ActionInvoked`
//! signal. A `default` action means the card was clicked: the window of
//! the process that sent the notification (or of a parent process, or
//! failing that the window whose class matches the notification's
//! desktop entry or app name) is focused. Only messages the daemon itself
//! sent are trusted, matched by its unique bus name.
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::system::binary::omarchist_binary;
use crate::system::fs::write_atomic;

pub const UNIT: &str = "omarchist-notification-focus.service";
const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
/// Notifications remembered for a later click; the oldest are forgotten.
const REMEMBERED: usize = 256;
/// Lets the app act on the click (open the chat) before it is raised.
const FOCUS_DELAY: Duration = Duration::from_millis(150);

/// `~/.config/systemd/user/omarchist-notification-focus.service`
pub fn unit_path() -> Result<PathBuf> {
    dirs::home_dir()
        .map(|home| home.join(".config/systemd/user").join(UNIT))
        .ok_or(Error::UnknownDirectory("home"))
}

pub fn unit_text(binary: &str) -> String {
    let exec = binary.replace('%', "%%").replace('"', "\\\"");
    format!(
        "[Unit]\n\
         Description=Omarchist: bring an app forward when its notification is clicked\n\
         PartOf=graphical-session.target\n\
         After=graphical-session.target\n\
         \n\
         [Service]\n\
         ExecStart=\"{exec}\" notification-focus run\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy=graphical-session.target\n"
    )
}

fn systemctl(args: &[&str]) -> Result<bool> {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .map_err(|e| Error::io("Could not run systemctl", e))
}

pub fn is_enabled() -> bool {
    unit_path().is_ok_and(|path| path.is_file())
        && systemctl(&["is-enabled", "--quiet", UNIT]).unwrap_or(false)
}

pub fn is_active() -> bool {
    systemctl(&["is-active", "--quiet", UNIT]).unwrap_or(false)
}

pub fn enable() -> Result<()> {
    let path = unit_path()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| Error::io("Failed to create the systemd user folder", e))?;
    }
    write_atomic(
        &path,
        unit_text(&omarchist_binary()),
        "the notification focus service",
    )?;
    systemctl(&["daemon-reload"])?;
    if systemctl(&["enable", "--now", UNIT])? {
        Ok(())
    } else {
        let _ = std::fs::remove_file(&path);
        let _ = systemctl(&["daemon-reload"]);
        Err(Error::Invalid(
            "systemd could not start the notification focus service".to_string(),
        ))
    }
}

pub fn disable() -> Result<()> {
    let path = unit_path()?;
    if path.is_file() {
        systemctl(&["disable", "--now", UNIT])?;
        std::fs::remove_file(&path)
            .map_err(|e| Error::io("Failed to remove the notification focus service", e))?;
        systemctl(&["daemon-reload"])?;
    }
    Ok(())
}

/// Turns the service on or off to match the setting.
pub fn apply(on: bool) -> Result<()> {
    if on { enable() } else { disable() }
}

/// Run at startup: makes the service match the saved setting and point at
/// this binary, restarting it when the unit had to change.
pub fn refresh(on: bool) -> Result<()> {
    let path = unit_path()?;
    if !on {
        return if path.is_file() { disable() } else { Ok(()) };
    }
    let wanted = unit_text(&omarchist_binary());
    if std::fs::read_to_string(&path).ok().as_deref() == Some(wanted.as_str()) && is_active() {
        return Ok(());
    }
    enable()?;
    systemctl(&["restart", UNIT])?;
    Ok(())
}

/// What a notification said about where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Origin {
    /// The sending process and its parents, nearest first.
    pub pids: Vec<u32>,
    pub desktop_entry: String,
    pub app_name: String,
}

/// One line of `busctl monitor --json=short`.
#[derive(Debug, Deserialize)]
pub struct BusMessage {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub sender: String,
    #[serde(default)]
    pub destination: String,
    #[serde(default)]
    pub cookie: u64,
    #[serde(default)]
    pub reply_cookie: u64,
    #[serde(default)]
    pub member: String,
    #[serde(default)]
    pub payload: Payload,
}

#[derive(Debug, Default, Deserialize)]
pub struct Payload {
    #[serde(default)]
    pub data: Vec<Value>,
}

/// What to do after a bus message.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Nothing,
    Focus(Origin),
    /// The daemon's name changed hands; watch the new one.
    Restart,
}

/// Follows notifications from the `Notify` call, through the id the daemon
/// answers with, to a click.
pub struct Tracker {
    daemon: String,
    calls: VecDeque<((String, u64), Origin)>,
    live: VecDeque<(u64, Origin)>,
}

impl Tracker {
    pub fn new(daemon: &str) -> Self {
        Self {
            daemon: daemon.to_string(),
            calls: VecDeque::new(),
            live: VecDeque::new(),
        }
    }

    /// `origin_of(sender, hints pid)` looks up the sending process.
    pub fn handle(
        &mut self,
        msg: BusMessage,
        origin_of: impl Fn(&str, Option<u32>) -> Vec<u32>,
    ) -> Step {
        match (msg.kind.as_str(), msg.member.as_str()) {
            ("method_call", "Notify") if msg.destination == self.daemon => {
                let data = &msg.payload.data;
                let app_name = data.first().and_then(Value::as_str).unwrap_or("");
                let hints = data.get(6);
                let hint = |key: &str| hints.and_then(|h| h.get(key)).and_then(|h| h.get("data"));
                let desktop_entry = hint("desktop-entry").and_then(Value::as_str).unwrap_or("");
                let hinted_pid = hint("sender-pid")
                    .and_then(Value::as_u64)
                    .and_then(|p| u32::try_from(p).ok());
                let origin = Origin {
                    pids: origin_of(&msg.sender, hinted_pid),
                    desktop_entry: desktop_entry.chars().take(128).collect(),
                    app_name: app_name.chars().take(128).collect(),
                };
                push_bounded(&mut self.calls, ((msg.sender, msg.cookie), origin));
                Step::Nothing
            }
            ("method_return", _) if msg.sender == self.daemon => {
                let key = (msg.destination, msg.reply_cookie);
                if let Some(at) = self.calls.iter().position(|(k, _)| *k == key)
                    && let Some((_, origin)) = self.calls.remove(at)
                    && let Some(id) = msg.payload.data.first().and_then(Value::as_u64)
                {
                    self.live.retain(|(live, _)| *live != id);
                    push_bounded(&mut self.live, (id, origin));
                }
                Step::Nothing
            }
            ("signal", "ActionInvoked") if msg.sender == self.daemon => {
                let data = &msg.payload.data;
                let id = data.first().and_then(Value::as_u64);
                let action = data.get(1).and_then(Value::as_str);
                match (id, action) {
                    (Some(id), Some("default")) => self
                        .live
                        .iter()
                        .find(|(live, _)| *live == id)
                        .map(|(_, origin)| Step::Focus(origin.clone()))
                        .unwrap_or(Step::Nothing),
                    _ => Step::Nothing,
                }
            }
            ("signal", "NameOwnerChanged") if msg.sender == "org.freedesktop.DBus" => {
                if msg.payload.data.first().and_then(Value::as_str) == Some(NOTIFICATIONS) {
                    Step::Restart
                } else {
                    Step::Nothing
                }
            }
            _ => Step::Nothing,
        }
    }
}

fn push_bounded<T>(queue: &mut VecDeque<T>, item: T) {
    if queue.len() >= REMEMBERED {
        queue.pop_front();
    }
    queue.push_back(item);
}

/// A Hyprland window, as `hyprctl -j clients` lists it.
#[derive(Debug, Clone, Deserialize)]
pub struct Client {
    pub address: String,
    #[serde(default)]
    pub pid: i64,
    #[serde(default)]
    pub class: String,
    #[serde(default, rename = "focusHistoryID")]
    pub focus_history_id: i64,
}

fn simplified(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// The window to raise: one owned by the sender or its nearest parent;
/// failing that one whose class names the desktop entry or the app. The
/// most recently used of several wins.
pub fn pick_window<'a>(origin: &Origin, clients: &'a [Client]) -> Option<&'a Client> {
    let recent = |a: &&Client, b: &&Client| a.focus_history_id.cmp(&b.focus_history_id);
    for pid in &origin.pids {
        if let Some(client) = clients
            .iter()
            .filter(|c| c.pid == i64::from(*pid))
            .min_by(recent)
        {
            return Some(client);
        }
    }
    let entry = simplified(
        origin
            .desktop_entry
            .strip_suffix(".desktop")
            .unwrap_or(&origin.desktop_entry),
    );
    let app = simplified(&origin.app_name);
    let names_app = |class: &str| {
        let class = simplified(class);
        !class.is_empty()
            && ((!entry.is_empty() && (class == entry || class.ends_with(&entry)))
                || (app.len() >= 3
                    && (class == app || class.contains(&app) || app.contains(&class))))
    };
    clients
        .iter()
        .filter(|c| names_app(&c.class))
        .min_by(recent)
}

fn is_unique_name(name: &str) -> bool {
    name.len() > 1
        && name.starts_with(':')
        && name[1..].chars().all(|c| c.is_ascii_digit() || c == '.')
}

fn bus_call(member: &str, arg: &str) -> Option<String> {
    let output = Command::new("busctl")
        .args([
            "--user",
            "call",
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            member,
            "s",
            arg,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The daemon's unique name (`:1.111`).
fn daemon_name() -> Option<String> {
    let reply = bus_call("GetNameOwner", NOTIFICATIONS)?;
    let name = reply.strip_prefix("s ")?.trim_matches('"').to_string();
    is_unique_name(&name).then_some(name)
}

fn parent_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name is in parentheses and may contain spaces.
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// The process behind a bus connection (the bus says, the hint is only
/// a fallback), then its parents up to init.
fn origin_pids(sender: &str, hinted: Option<u32>) -> Vec<u32> {
    let from_bus = is_unique_name(sender)
        .then(|| bus_call("GetConnectionUnixProcessID", sender))
        .flatten()
        .and_then(|reply| reply.strip_prefix("u ")?.parse::<u32>().ok());
    let mut pids = Vec::new();
    let mut next = from_bus.or(hinted);
    while let Some(pid) = next {
        if pid <= 1 || pids.contains(&pid) || pids.len() >= 32 {
            break;
        }
        pids.push(pid);
        next = parent_of(pid);
    }
    pids
}

fn clients() -> Vec<Client> {
    Command::new("hyprctl")
        .args(["-j", "clients"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .unwrap_or_default()
}

fn is_window_address(address: &str) -> bool {
    address.len() > 2
        && address.starts_with("0x")
        && address[2..].chars().all(|c| c.is_ascii_hexdigit())
}

fn focus(origin: &Origin) {
    let clients = clients();
    let Some(client) = pick_window(origin, &clients) else {
        return;
    };
    if !is_window_address(&client.address) {
        return;
    }
    let dispatch = format!(
        "hl.dsp.focus({{window = hl.get_window(\"address:{}\")}})",
        client.address
    );
    let _ = Command::new("hyprctl")
        .args(["dispatch", &dispatch])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Watches until stopped; what the service runs. Restarts the monitor
/// when the notification daemon restarts.
pub fn run() -> Result<()> {
    loop {
        let Some(daemon) = daemon_name() else {
            std::thread::sleep(Duration::from_secs(2));
            continue;
        };
        let matches = [
            format!(
                "type='method_call',destination='{daemon}',interface='{NOTIFICATIONS}',member='Notify'"
            ),
            format!("type='method_return',sender='{daemon}'"),
            format!(
                "type='signal',sender='{daemon}',interface='{NOTIFICATIONS}',member='ActionInvoked'"
            ),
            format!(
                "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{NOTIFICATIONS}'"
            ),
        ];
        let mut command = Command::new("busctl");
        command.args(["--user", "monitor", "--json=short"]);
        for m in &matches {
            command.arg("--match").arg(m);
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Error::io("Could not run busctl monitor", e))?;
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            return Err(Error::Invalid("busctl monitor has no output".to_string()));
        };
        let mut tracker = Tracker::new(&daemon);
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let Ok(msg) = serde_json::from_str::<BusMessage>(&line) else {
                continue;
            };
            match tracker.handle(msg, origin_pids) {
                Step::Nothing => {}
                Step::Focus(origin) => {
                    std::thread::sleep(FOCUS_DELAY);
                    focus(&origin);
                }
                Step::Restart => break,
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(json: &str) -> BusMessage {
        serde_json::from_str(json).unwrap()
    }

    fn notify(sender: &str, cookie: u64, app: &str) -> BusMessage {
        msg(&format!(
            r#"{{"type":"method_call","cookie":{cookie},"sender":"{sender}","destination":":1.111","member":"Notify","payload":{{"type":"susssasa{{sv}}i","data":["{app}",0,"","t","b",["default","Open"],{{"desktop-entry":{{"type":"s","data":"org.telegram.desktop"}},"sender-pid":{{"type":"x","data":42}}}},-1]}}}}"#
        ))
    }

    fn reply(to: &str, cookie: u64, id: u64, from: &str) -> BusMessage {
        msg(&format!(
            r#"{{"type":"method_return","reply_cookie":{cookie},"sender":"{from}","destination":"{to}","payload":{{"type":"u","data":[{id}]}}}}"#
        ))
    }

    fn invoked(id: u64, action: &str, from: &str) -> BusMessage {
        msg(&format!(
            r#"{{"type":"signal","sender":"{from}","member":"ActionInvoked","payload":{{"type":"us","data":[{id},"{action}"]}}}}"#
        ))
    }

    fn pids(_: &str, hinted: Option<u32>) -> Vec<u32> {
        hinted.into_iter().collect()
    }

    #[test]
    fn a_click_on_a_tracked_notification_focuses_its_sender() {
        let mut t = Tracker::new(":1.111");
        assert_eq!(
            t.handle(notify(":1.5", 7, "Telegram Desktop"), pids),
            Step::Nothing
        );
        assert_eq!(
            t.handle(reply(":1.5", 7, 14, ":1.111"), pids),
            Step::Nothing
        );
        let Step::Focus(origin) = t.handle(invoked(14, "default", ":1.111"), pids) else {
            panic!("expected a focus");
        };
        assert_eq!(origin.pids, vec![42]);
        assert_eq!(origin.desktop_entry, "org.telegram.desktop");
        assert_eq!(origin.app_name, "Telegram Desktop");
    }

    #[test]
    fn only_the_default_action_from_the_daemon_counts() {
        let mut t = Tracker::new(":1.111");
        t.handle(notify(":1.5", 7, "app"), pids);
        t.handle(reply(":1.5", 7, 14, ":1.111"), pids);
        assert_eq!(
            t.handle(invoked(14, "reply", ":1.111"), pids),
            Step::Nothing
        );
        assert_eq!(
            t.handle(invoked(14, "default", ":1.66"), pids),
            Step::Nothing
        );
        assert_eq!(
            t.handle(invoked(15, "default", ":1.111"), pids),
            Step::Nothing
        );
    }

    #[test]
    fn a_reply_from_anyone_but_the_daemon_is_ignored() {
        let mut t = Tracker::new(":1.111");
        t.handle(notify(":1.5", 7, "app"), pids);
        t.handle(reply(":1.5", 7, 14, ":1.66"), pids);
        assert_eq!(
            t.handle(invoked(14, "default", ":1.111"), pids),
            Step::Nothing
        );
    }

    #[test]
    fn the_daemon_changing_hands_restarts_the_watch() {
        let mut t = Tracker::new(":1.111");
        let changed = msg(
            r#"{"type":"signal","sender":"org.freedesktop.DBus","member":"NameOwnerChanged","payload":{"type":"sss","data":["org.freedesktop.Notifications",":1.111",""]}}"#,
        );
        assert_eq!(t.handle(changed, pids), Step::Restart);
    }

    #[test]
    fn memory_is_bounded() {
        let mut t = Tracker::new(":1.111");
        for i in 0..(REMEMBERED as u64 + 50) {
            t.handle(notify(":1.5", i, "app"), pids);
            t.handle(reply(":1.5", i, i, ":1.111"), pids);
        }
        assert!(t.live.len() <= REMEMBERED);
        assert!(t.calls.len() <= REMEMBERED);
    }

    fn client(address: &str, pid: i64, class: &str, recent: i64) -> Client {
        Client {
            address: address.to_string(),
            pid,
            class: class.to_string(),
            focus_history_id: recent,
        }
    }

    #[test]
    fn the_sender_window_wins_then_a_parent_then_the_class() {
        let clients = vec![
            client("0x1", 100, "org.telegram.desktop", 3),
            client("0x2", 200, "chromium", 1),
            client("0x3", 200, "chromium", 0),
        ];
        let by_pid = Origin {
            pids: vec![999, 200],
            ..Default::default()
        };
        assert_eq!(pick_window(&by_pid, &clients).unwrap().address, "0x3");
        let by_entry = Origin {
            pids: vec![999],
            desktop_entry: "org.telegram.desktop.desktop".to_string(),
            app_name: String::new(),
        };
        assert_eq!(pick_window(&by_entry, &clients).unwrap().address, "0x1");
        let by_app = Origin {
            app_name: "Telegram Desktop".to_string(),
            ..Default::default()
        };
        assert_eq!(pick_window(&by_app, &clients).unwrap().address, "0x1");
        let unknown = Origin {
            app_name: "notify-send".to_string(),
            ..Default::default()
        };
        assert!(pick_window(&unknown, &clients).is_none());
    }

    #[test]
    fn only_well_formed_names_and_addresses_pass() {
        assert!(is_unique_name(":1.111"));
        assert!(!is_unique_name("org.x"));
        assert!(!is_unique_name(":1.1'"));
        assert!(is_window_address("0x55d0a1b2"));
        assert!(!is_window_address("0x55\")"));
        assert!(!is_window_address("0x"));
    }

    #[test]
    fn the_unit_runs_the_watcher() {
        let text = unit_text("/usr/bin/omarchist");
        assert!(text.contains("ExecStart=\"/usr/bin/omarchist\" notification-focus run"));
    }
}

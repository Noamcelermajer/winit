//! Compares `prepare_layout` before and after the fix for dead keys on the real `ToUnicodeEx`.
//!
//! ```text
//! cargo test -p winit-win32 --lib -- --ignored --exact --nocapture --test-threads=1 \
//!     dead_key_check::dead_key_check
//! ```
//!
//! The environment variable `DEAD_KEY_CHECK` selects the layouts:
//! - not set: the layouts that are already installed. Nothing is loaded.
//! - `load-layouts`: loads German, French, US-International, US and German Extended (E1) with
//!   `LoadKeyboardLayoutW`. The fix is expected to change the accents of the last one only.
//! - `simulate`: US, with dead keys added by `probe::simulated`. This only tests the check itself.
//!
//! `old` and `fixed` are the complete `keyboard_layout.rs` of both versions, see `build.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayoutList, HKL, KLF_NOTELLSHELL, LoadKeyboardLayoutW, MAPVK_VK_TO_VSC_EX,
    MapVirtualKeyExW, VK_CAPITAL, VK_CONTROL, VK_MENU, VK_SHIFT, VK_SPACE,
};

use crate::util::{WIN10_BUILD_VERSION, encode_wide};

#[allow(dead_code)]
mod old {
    include!(concat!(env!("OUT_DIR"), "/old.rs"));

    pub(super) fn prepare(hkl: u64) -> super::Table {
        super::table!(LayoutCache::prepare_layout(hkl))
    }
}

#[allow(dead_code)]
mod fixed {
    include!(concat!(env!("OUT_DIR"), "/fixed.rs"));

    pub(super) fn prepare(hkl: u64) -> super::Table {
        super::table!(LayoutCache::prepare_layout(hkl))
    }

    /// Without consuming a pending dead key first.
    pub(super) fn prepare_without_clearing(hkl: u64) -> super::Table {
        super::table!(LayoutCache::build_layout(hkl, true))
    }
}

/// Everything in a `Layout`, as text.
type Table = BTreeMap<String, String>;

macro_rules! table {
    ($layout:expr) => {{
        let layout = $layout;
        let mut table = super::Table::new();
        table.insert("has_alt_graph".into(), layout.has_alt_graph.to_string());
        for (vk, key) in &layout.numlock_on_keys {
            table.insert(format!("numlock on, vk {vk:#04x}"), format!("{key:?}"));
        }
        for (vk, key) in &layout.numlock_off_keys {
            table.insert(format!("numlock off, vk {vk:#04x}"), format!("{key:?}"));
        }
        for (mods, keys) in &layout.keys {
            for (code, key) in keys {
                let mods = super::mods_name(mods.bits());
                table.insert(format!("{mods} {code:?}"), format!("{key:?}"));
            }
        }
        table
    }};
}
use table;

pub(crate) mod probe {
    use std::cell::{Cell, RefCell};

    use windows_sys::Win32::UI::Input::KeyboardAndMouse as win32;

    use super::*;

    #[derive(Default)]
    pub struct Recording {
        pub calls: usize,
        /// Calls without the flag that keeps the keyboard state.
        pub state_changing: usize,
        /// The call, and the accent that this process sees afterwards.
        pub pending: Vec<String>,
        /// How often another process saw an accent after a call.
        pub pending_elsewhere: usize,
        pub other_process: Option<OtherProcess>,
    }

    thread_local! {
        pub static RECORDING: RefCell<Option<Recording>> = const { RefCell::new(None) };
        static SIMULATED_PENDING: Cell<Option<u16>> = const { Cell::new(None) };
    }

    /// This is what `old` and `fixed` call.
    #[allow(non_snake_case, clippy::too_many_arguments)]
    pub unsafe fn ToUnicodeEx(
        vk: u32,
        scancode: u32,
        key_state: *const u8,
        buffer: *mut u16,
        len: i32,
        flags: u32,
        hkl: HKL,
    ) -> i32 {
        let key_state = unsafe { &*key_state.cast::<[u8; 256]>() };
        let buffer = unsafe { std::slice::from_raw_parts_mut(buffer, len as usize) };
        let result = raw(vk, scancode, key_state, buffer, flags, hkl);
        RECORDING.with_borrow_mut(|recording| {
            let Some(recording) = recording else { return };
            recording.calls += 1;
            recording.state_changing += (flags & 4 == 0) as usize;
            let seen = peek(hkl as u64);
            if seen != " " {
                let mods = mods_name(mods_from_state(key_state));
                recording.pending.push(format!("{mods} vk {vk:#04x}: {seen:?}"));
            }
            if let Some(other) = &mut recording.other_process {
                recording.pending_elsewhere += (other.peek(hkl as u64) != " ") as usize;
            }
        });
        result
    }

    /// Calls Windows without recording it.
    pub fn raw(
        vk: u32,
        scancode: u32,
        key_state: &[u8; 256],
        buffer: &mut [u16],
        flags: u32,
        hkl: HKL,
    ) -> i32 {
        let windows = |buffer: &mut [u16], flags| unsafe {
            let (state, len) = (key_state.as_ptr(), buffer.len() as i32);
            win32::ToUnicodeEx(vk, scancode, state, buffer.as_mut_ptr(), len, flags, hkl)
        };
        if is_simulation() {
            let mods = mods_from_state(key_state);
            simulated(vk, mods, buffer, flags, |buffer| windows(buffer, 4))
        } else {
            windows(buffer, flags)
        }
    }

    pub fn is_simulation() -> bool {
        env::var("DEAD_KEY_CHECK").is_ok_and(|mode| mode == "simulate")
    }

    /// A US layout where three keys are dead keys.
    fn simulated(
        vk: u32,
        mods: u8,
        buffer: &mut [u16],
        flags: u32,
        us: impl Fn(&mut [u16]) -> i32,
    ) -> i32 {
        let pending = SIMULATED_PENDING.get();
        let accent = match (vk, mods) {
            (0xc0, 0 | 8) => Some('`' as u16),
            (0xc0, 1 | 9) => Some('~' as u16),
            (0xdd, 0 | 8) => Some('^' as u16),
            _ => None,
        };
        let (output, now_pending) = match (accent, pending) {
            (Some(accent), None) => {
                buffer[0] = accent;
                if flags & 4 == 0 {
                    SIMULATED_PENDING.set(Some(accent));
                }
                return -1;
            },
            (Some(accent), Some(pending)) => (vec![pending, accent], None),
            (None, pending) => {
                let len = us(buffer);
                if len <= 0 {
                    return len;
                }
                let typed = buffer[..len as usize].to_vec();
                let output = match pending {
                    Some(pending) if typed == [' ' as u16] => vec![pending],
                    Some(pending) => [vec![pending], typed].concat(),
                    None => typed,
                };
                (output, None)
            },
        };
        buffer[..output.len()].copy_from_slice(&output);
        if flags & 4 == 0 {
            SIMULATED_PENDING.set(now_pending);
        }
        output.len() as i32
    }
}

fn mods_from_state(key_state: &[u8; 256]) -> u8 {
    let down = |vk: u16| key_state[vk as usize] & 0x80 != 0;
    down(VK_SHIFT) as u8
        | (down(VK_CONTROL) as u8) << 1
        | (down(VK_MENU) as u8) << 2
        | (key_state[VK_CAPITAL as usize] & 1) << 3
}

fn state_from_mods(mods: u8) -> [u8; 256] {
    let mut key_state = [0; 256];
    key_state[VK_SHIFT as usize] = (mods & 1) << 7;
    key_state[VK_CONTROL as usize] = (mods >> 1 & 1) << 7;
    key_state[VK_MENU as usize] = (mods >> 2 & 1) << 7;
    key_state[VK_CAPITAL as usize] = mods >> 3 & 1;
    key_state
}

fn mods_name(mods: u8) -> String {
    let names = ["Shift", "Ctrl", "Alt", "Caps"];
    let names: Vec<_> = (0..4).filter(|bit| mods >> bit & 1 != 0).map(|bit| names[bit]).collect();
    format!("[{}]", names.join("+"))
}

/// Looks up one key. Returns what `ToUnicodeEx` returned and the text in the buffer.
fn look_up(hkl: u64, vk: u32, mods: u8, flags: u32) -> (i32, String) {
    let scancode = unsafe { MapVirtualKeyExW(vk, MAPVK_VK_TO_VSC_EX, hkl as HKL) };
    let mut buffer = [0; 8];
    let len = probe::raw(vk, scancode, &state_from_mods(mods), &mut buffer, flags, hkl as HKL);
    (len, String::from_utf16_lossy(&buffer[..len.unsigned_abs().min(8) as usize]))
}

/// Looks at the space bar without changing the state. It is `" "` unless a dead key is pending.
///
/// `check_detector` verifies both claims.
fn peek(hkl: u64) -> String {
    look_up(hkl, VK_SPACE as u32, 0, 4).1
}

/// Types a space.
fn type_space(hkl: u64) -> String {
    look_up(hkl, VK_SPACE as u32, 0, 0).1
}

/// Makes sure that nothing is pending.
fn clear(hkl: u64) {
    type_space(hkl);
    type_space(hkl);
    assert_eq!(type_space(hkl), " ", "the space bar doesn't type a space");
}

#[derive(Debug)]
struct DeadKey {
    vk: u32,
    mods: u8,
    accent: String,
}

/// Compares `peek` with typing a real space after every key, and returns the dead keys.
fn check_detector(hkl: u64, problems: &mut Vec<String>) -> Vec<DeadKey> {
    let mut dead_keys = Vec::new();
    for mods in 0..16 {
        for vk in 0..256 {
            if unsafe { MapVirtualKeyExW(vk, MAPVK_VK_TO_VSC_EX, hkl as HKL) } == 0 {
                continue;
            }
            let mut expect = |what: &str, ok: bool| {
                if !ok {
                    problems.push(format!("detector: {what} ({} vk {vk:#04x})", mods_name(mods)));
                }
            };

            // Press the key, look twice, and then find out what really was pending.
            clear(hkl);
            let (len, _) = look_up(hkl, vk, mods, 0);
            let (first, second) = (peek(hkl), peek(hkl));
            let typed = type_space(hkl);
            expect("looking gives the same as typing a space", first == typed);
            expect("looking doesn't change the state", first == second);
            expect("an accent is seen after dead keys only", (len < 0) == (first != " "));
            expect("nothing is pending after the space", peek(hkl) == " ");

            // The same key with flag 4, which the fix relies on.
            clear(hkl);
            let (keep_len, accent) = look_up(hkl, vk, mods, 4);
            let seen = peek(hkl);
            let typed = type_space(hkl);
            expect("flag 4 returns the same length", keep_len == len);
            expect("flag 4 leaves nothing pending", seen == " " && typed == " ");

            if len < 0 {
                dead_keys.push(DeadKey { vk, mods, accent });
            }
        }
    }
    clear(hkl);
    dead_keys
}

/// A second process that looks for pending dead keys.
pub(crate) struct OtherProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl OtherProcess {
    fn start() -> Self {
        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", "--nocapture", "--test-threads=1"])
            .arg("dead_key_check::dead_key_check")
            .env("DEAD_KEY_CHECK_OTHER_PROCESS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self { child, stdin, stdout }
    }

    /// The other side of `ask`.
    fn run() {
        for line in std::io::stdin().lines() {
            let line = line.unwrap();
            let answer = match line.split_once(' ').unwrap() {
                ("load", name) => load_layout(name).to_string(),
                ("peek", hkl) => peek(hkl.parse().unwrap()),
                _ => unreachable!(),
            };
            println!("answer<{answer}>");
        }
    }

    fn ask(&mut self, question: &str) -> String {
        writeln!(self.stdin, "{question}").unwrap();
        loop {
            let mut line = String::new();
            assert_ne!(self.stdout.read_line(&mut line).unwrap(), 0, "the other process ended");
            // The test harness also prints something.
            if let Some((_, answer)) = line.split_once("answer<") {
                return answer.trim_end().strip_suffix('>').unwrap().to_owned();
            }
        }
    }

    fn peek(&mut self, hkl: u64) -> String {
        self.ask(&format!("peek {hkl}"))
    }

    fn stop(mut self) {
        drop(self.stdin);
        self.child.wait().unwrap();
    }
}

const GERMAN_E1: &str = "German Extended (E1)";

fn load_layout(name: &str) -> u64 {
    unsafe { LoadKeyboardLayoutW(encode_wide(name).as_ptr(), KLF_NOTELLSHELL) as u64 }
}

/// Runs `prepare` and looks for a pending dead key after every call of `ToUnicodeEx`.
fn record(
    hkl: u64,
    other_process: &mut Option<OtherProcess>,
    prepare: fn(u64) -> Table,
) -> (Table, probe::Recording) {
    clear(hkl);
    let recording = probe::Recording { other_process: other_process.take(), ..Default::default() };
    probe::RECORDING.set(Some(recording));
    let table = prepare(hkl);
    let mut recording = probe::RECORDING.take().unwrap();
    *other_process = recording.other_process.take();
    clear(hkl);
    (table, recording)
}

fn check_layout(
    name: &str,
    hkl: u64,
    expected_accents: &[&str],
    accents_change: bool,
    other_process: &mut Option<OtherProcess>,
) -> Vec<String> {
    let mut problems = Vec::new();
    println!("\n== {name}, HKL {:#010x}", hkl as u32);

    let dead_keys = check_detector(hkl, &mut problems);
    let accents: BTreeSet<_> = dead_keys.iter().map(|key| key.accent.as_str()).collect();
    println!("dead keys (with modifiers): {}, accents: {accents:?}", dead_keys.len());
    if accents != expected_accents.iter().copied().collect() {
        problems.push(format!("expected the accents {expected_accents:?}"));
    }

    if let (Some(other), Some(key)) = (other_process.as_mut(), dead_keys.first()) {
        look_up(hkl, key.vk, key.mods, 0);
        let (here, there) = (peek(hkl), other.peek(hkl));
        let shared = if here == there { "sees it too" } else { "doesn't see it" };
        println!("a dead key pressed in this process: another process {shared}");
        clear(hkl);
    }

    // 1. Accents that are left pending
    let (old_table, old) = record(hkl, other_process, old::prepare);
    let (fixed_table, fixed) = record(hkl, other_process, fixed::prepare);
    println!("ToUnicodeEx calls in prepare_layout          old   fixed");
    let row = |what: &str, old: usize, fixed: usize| println!("  {what:<40} {old:>5}   {fixed:>5}");
    row("all", old.calls, fixed.calls);
    row("that can change the keyboard state", old.state_changing, fixed.state_changing);
    row("that leave an accent pending", old.pending.len(), fixed.pending.len());
    if other_process.is_some() {
        let (old, fixed) = (old.pending_elsewhere, fixed.pending_elsewhere);
        row("  ... as seen by another process", old, fixed);
    }
    for call in &old.pending {
        println!("    old: {call}");
    }
    for call in &fixed.pending {
        println!("    FIXED: {call}");
    }
    if !fixed.pending.is_empty() || fixed.pending_elsewhere != 0 {
        problems.push("the fixed code leaves an accent pending".into());
    }
    if old.pending.is_empty() != dead_keys.is_empty() {
        problems.push("the old code should leave accents pending if there are dead keys".into());
    }

    // 2. The tables
    let keys: BTreeSet<_> = old_table.keys().chain(fixed_table.keys()).collect();
    let different: Vec<_> =
        keys.iter().filter(|key| old_table.get(**key) != fixed_table.get(**key)).collect();
    let dead_entries = fixed_table.values().filter(|key| key.starts_with("Dead(")).count();
    println!(
        "key table: {} entries, {dead_entries} dead, {} different between old and fixed",
        keys.len(),
        different.len()
    );
    for key in &different {
        println!("    {key}: old {:?}, fixed {:?}", old_table.get(**key), fixed_table.get(**key));
    }
    // Pressing a dead key twice doesn't give the accent on every layout. The old code stored that.
    let is_dead = |table: &Table, key: &str| table.get(key).is_some_and(|k| k.starts_with("Dead("));
    let only_accents =
        different.iter().all(|key| is_dead(&old_table, key) && is_dead(&fixed_table, key));
    if accents_change && (different.is_empty() || !only_accents) {
        problems.push("expected different accents and no other difference".into());
    }
    if !accents_change && !different.is_empty() {
        problems.push("the key tables are different".into());
    }

    // 3. An accent that is already pending
    let (mut correct, mut consumed, mut wrong_without_clearing) = (0, 0, 0);
    for key in &dead_keys {
        let press = || {
            clear(hkl);
            look_up(hkl, key.vk, key.mods, 0);
            assert_ne!(peek(hkl), " ");
        };
        press();
        correct += (fixed::prepare(hkl) == fixed_table) as usize;
        consumed += (peek(hkl) == " ") as usize;
        press();
        wrong_without_clearing += (fixed::prepare_without_clearing(hkl) != fixed_table) as usize;
        clear(hkl);
    }
    println!("accent pending before the fixed prepare_layout, {} cases:", dead_keys.len());
    println!("  table is correct: {correct}, accent is consumed: {consumed}");
    println!(
        "  for comparison, table is wrong without the clearing step: {wrong_without_clearing}"
    );
    let all = dead_keys.len();
    if (correct, consumed) != (all, all) {
        problems.push("an accent that was pending before is not handled".into());
    }
    if wrong_without_clearing != all {
        problems.push("a pending accent should matter without the clearing step".into());
    }

    problems.iter().map(|problem| format!("{name}: {problem}")).collect()
}

#[test]
#[ignore = "run explicitly, see the module documentation"]
fn dead_key_check() {
    if env::var_os("DEAD_KEY_CHECK_OTHER_PROCESS").is_some() {
        return OtherProcess::run();
    }

    println!("\nWindows build {:?}", *WIN10_BUILD_VERSION);
    assert!(WIN10_BUILD_VERSION.is_some_and(|build| build >= 14393), "flag 4 is not supported");

    let mut other_process = (!probe::is_simulation()).then(OtherProcess::start);
    let mut problems = Vec::new();
    match env::var("DEAD_KEY_CHECK").as_deref() {
        Ok("load-layouts") => {
            for (name, id, hkl, accents) in [
                ("German", "00000407", 0x0407_0407, &["^", "´", "`"][..]),
                ("French", "0000040C", 0x040c_040c, &["^", "¨", "~", "`"]),
                // The high word is not the language, but 0xf000 plus the layout's "Layout Id".
                ("US-International", "00020409", 0xf001_0409, &["'", "\"", "`", "~", "^"]),
                ("US", "00000409", 0x0409_0409, &[]),
                (GERMAN_E1, "00020407", 0xf0d0_0407, &[
                    "^", "´", "`", "¨", "¯", "¸", "ʼ", "ˀ", "ˇ", "ˌ", "ˍ", "ˏ", "˗", "˘", "˙", "˚",
                    "˛", "˜", "˝", "˟",
                ]),
            ] {
                // For a layout that it can't load, Windows may return another one.
                let loaded = load_layout(id);
                assert_eq!(loaded as u32, hkl, "{name} was not loaded, got {loaded:#x}");
                let other = other_process.as_mut().unwrap().ask(&format!("load {id}"));
                assert_eq!(other, loaded.to_string(), "{name} in the other process");
                problems.extend(check_layout(
                    name,
                    loaded,
                    accents,
                    name == GERMAN_E1,
                    &mut other_process,
                ));
            }
        },
        Ok("simulate") => {
            println!("SIMULATED dead keys, this only tests the check itself");
            let accents = ["`", "~", "^"];
            problems = check_layout("Simulated", 0x0409_0409, &accents, false, &mut other_process);
        },
        Ok(mode) => panic!("unknown mode {mode}"),
        Err(_) => {
            let mut layouts = [0 as HKL; 32];
            let count = unsafe { GetKeyboardLayoutList(32, layouts.as_mut_ptr()) };
            for hkl in &layouts[..count as usize] {
                let name = format!("Installed {:08x}", *hkl as u32);
                problems.extend(check_layout(&name, *hkl as u64, &[], false, &mut other_process));
            }
        },
    }
    if let Some(other_process) = other_process {
        other_process.stop();
    }

    println!();
    for problem in problems.iter().take(40) {
        println!("PROBLEM: {problem}");
    }
    if problems.is_empty() {
        println!("RESULT: PASS");
    } else {
        println!("RESULT: FAIL, {} problems", problems.len());
        panic!("the check failed");
    }
}

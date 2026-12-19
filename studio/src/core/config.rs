//! Persistent settings (JSON in the OS config dir): tool paths, ports, project.

use super::boards::{self, BoardId};
use super::openocd::OcdConfig;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Settings that belong to one board (work and home can have different boards,
/// projects and USB-UART adapters). The selected board's values live in the
/// flat fields of `Config`; the others wait here.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Slot {
    pub project_dir: String,
    pub build_cmd: String,
    pub proto_port: String,
    pub log_port: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FirmwareProfile {
    #[default]
    Swd,
    PrimGpt,
}

impl FirmwareProfile {
    pub fn label(self) -> &'static str {
        match self {
            Self::Swd => "Только SWD",
            Self::PrimGpt => "primGPT",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectOptions {
    pub profile: Option<FirmwareProfile>,
    pub elf: String,
}

/// A firmware project used recently (any board): the switch list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recent {
    pub dir: String,
    pub board: BoardId,
    pub build_cmd: String,
    /// Unix seconds of the last time it was the active project.
    pub used: u64,
}

/// One build / flash / autotest run, kept across restarts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// Unix seconds when it finished.
    pub t: u64,
    pub dir: String,
    pub board: BoardId,
    /// "Сборка", "Прошивка", "Автотест hil.py".
    pub what: String,
    pub ok: bool,
    pub secs: f32,
    /// "main a1b2c3d +изм." at the start of the run, empty outside git.
    pub git: String,
}

pub const RECENT_MAX: usize = 12;
pub const HISTORY_MAX: usize = 60;

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Windows canonical paths can use a prefix that users and OpenOCD do not need.
pub fn display_path(path: &str) -> Cow<'_, str> {
    match path.strip_prefix(r"\\?\UNC\") {
        Some(unc) => Cow::Owned(format!(r"\\{unc}")),
        None => Cow::Borrowed(path.strip_prefix(r"\\?\").unwrap_or(path)),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Board selected in the studio (Blue Pill F103 / Black Pill F411).
    pub board: BoardId,
    /// Per-board settings of the boards not selected now, by `BoardId::key()`.
    pub slots: BTreeMap<String, Slot>,
    /// Firmware project root (contains Core/, Makefile, build/).
    pub project_dir: String,
    pub ocd: OcdConfig,
    /// Folder with arm-none-eabi-* (empty = PATH).
    pub toolchain_dir: String,
    pub build_cmd: String,
    pub proto_port: String,
    pub log_port: String,
    pub poll_ms: u64,
    pub dark: bool,
    /// On every stop of the core, open its source line in the editor (`cursor -g file:line`).
    pub editor_follow: bool,
    /// Which editor opens a source line (Zed, VS Code, Cursor, TextEdit/Notepad, own command).
    pub editor_kind: super::editor::EditorKind,
    /// Own editor command for `EditorKind::Custom`: `prog {file}:{line}`; an older
    /// config holds a bare "cursor", "code" or a path here.
    pub editor_cmd: String,
    /// «Подлинность ПО»: signed packages screen and its line on «Обзор».
    pub trust_enabled: bool,
    /// Projects used recently, newest first.
    pub recent: Vec<Recent>,
    /// Overrides by project folder, independent of the hardware profile.
    pub projects: BTreeMap<String, ProjectOptions>,
    /// Build / flash / autotest runs, newest last.
    pub history: Vec<Run>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            board: BoardId::BluePill,
            slots: BTreeMap::new(),
            project_dir: default_project_dir(),
            ocd: OcdConfig::default(),
            toolchain_dir: String::new(),
            build_cmd: "make -j8".into(),
            proto_port: String::new(),
            log_port: String::new(),
            poll_ms: 1000,
            dark: true,
            editor_follow: false,
            editor_kind: Default::default(),
            editor_cmd: String::new(),
            trust_enabled: true,
            recent: vec![],
            projects: BTreeMap::new(),
            history: vec![],
        }
    }
}

impl Config {
    pub fn firmware_profile(&self) -> FirmwareProfile {
        if let Some(profile) = self.projects.get(&self.project_dir).and_then(|p| p.profile) {
            return profile;
        }
        // Recognize existing primGPT repositories on both boards. Unknown
        // projects start with SWD, without opening or probing a serial port.
        let root = Path::new(&self.project_dir);
        let prim = !self.project_dir.is_empty()
            && root.join("tools/hil.py").is_file()
            && std::fs::read_to_string(root.join("Core/Inc/DataFile.h"))
                .is_ok_and(|s| s.contains("CMD_PING") && s.contains("CMD_STATUS"));
        if prim { FirmwareProfile::PrimGpt } else { FirmwareProfile::Swd }
    }

    pub fn elf_override(&self) -> Option<PathBuf> {
        let saved = self.projects.get(&self.project_dir).map(|o| o.elf.clone()).unwrap_or_default();
        // no ELF chosen for this folder: the one the build command makes (build/superloop/…)
        let path = if saved.is_empty() { self.kind_build(self.build_kind()).1 } else { saved };
        (!path.is_empty()).then(|| Path::new(&self.project_dir).join(path))
    }

    /// Select another board: the current project, ports and build command are
    /// stashed for the old board and the new board's ones come back.
    pub fn switch_board(&mut self, to: BoardId) {
        if to == self.board {
            return;
        }
        let old = Slot {
            project_dir: self.project_dir.clone(),
            build_cmd: self.build_cmd.clone(),
            proto_port: self.proto_port.clone(),
            log_port: self.log_port.clone(),
        };
        self.slots.insert(self.board.key().into(), old);
        let s = self.slots.remove(to.key()).unwrap_or_default();
        let near = self.project_dir.clone();
        self.board = to;
        boards::set(to);
        self.project_dir = if is_project_of(Path::new(&s.project_dir), to) { s.project_dir } else { guess_project(to, &near) };
        self.build_cmd = if s.build_cmd.is_empty() { "make -j8".into() } else { s.build_cmd };
        self.proto_port = s.proto_port;
        self.log_port = s.log_port;
    }

    /// Put the active project on top of the recent list.
    pub fn touch_project(&mut self) {
        if self.project_dir.is_empty() {
            return;
        }
        self.recent.retain(|r| r.dir != self.project_dir);
        self.recent.insert(
            0,
            Recent { dir: self.project_dir.clone(), board: self.board, build_cmd: self.build_cmd.clone(), used: now_secs() },
        );
        self.recent.truncate(RECENT_MAX);
    }

    /// Make `dir` the active project. Its board is found by the linker
    /// script; returns true when that switched the board (then the caller
    /// reloads the SVD and closes the links). Err when `dir` is no project.
    pub fn use_project(&mut self, dir: &str) -> Result<bool, String> {
        let dir = dir.trim();
        // "~/..." typed by hand: the shell would expand it, the file system does not
        let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
        let expanded = match dir.strip_prefix("~") {
            Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\')) => format!("{home}{rest}"),
            _ => dir.to_string(),
        };
        let p = Path::new(&expanded);
        let board = board_of(p).ok_or_else(|| {
            let ld: Vec<&str> = BoardId::ALL.iter().map(|b| b.profile().marker).collect();
            format!("{dir}: не проект прошивки (нужны Core/ и {})", ld.join(" или "))
        })?;
        let dir = p.canonicalize().map(|c| c.to_string_lossy().into_owned()).unwrap_or_else(|_| dir.to_string());
        let switched = board != self.board;
        self.touch_project();
        if switched {
            self.switch_board(board);
        }
        let cmd = self.recent.iter().find(|r| r.dir == dir).map(|r| r.build_cmd.clone());
        self.project_dir = dir;
        let root = Path::new(&self.project_dir);
        let default = if !root.join("Makefile").is_file() && root.join("Debug/makefile").is_file() {
            "make -C Debug all -j8"
        } else {
            "make -j8"
        };
        self.build_cmd = build_cmd_for(root, cmd.as_deref().unwrap_or(default));
        self.touch_project();
        Ok(switched)
    }

    /// Started by another studio with `--project DIR [--elf REL]`: make DIR the
    /// active project (and remember its ELF) before the window opens.
    pub fn open_project_from_args(dir: &str, elf: Option<&str>) -> Result<(), String> {
        let mut c = Config::load();
        c.use_project(dir)?;
        if let Some(elf) = elf.map(str::trim).filter(|e| !e.is_empty()) {
            let key = c.project_dir.clone();
            c.projects.entry(key).or_default().elf = elf.to_string();
        }
        c.save();
        Ok(())
    }

    /// The project's Makefile can build the superloop variant (make VARIANT=superloop).
    pub fn has_variants(&self) -> bool {
        std::fs::read_to_string(Path::new(&self.project_dir).join("Makefile")).is_ok_and(|m| m.contains("VARIANT=superloop"))
    }

    /// The project's Makefile can also build the Rust/Embassy variant (make VARIANT=embassy).
    pub fn has_embassy(&self) -> bool {
        std::fs::read_to_string(Path::new(&self.project_dir).join("Makefile")).is_ok_and(|m| m.contains("VARIANT=embassy"))
    }

    /// Which variant the build command makes.
    pub fn build_kind(&self) -> super::FwKind {
        if self.build_cmd.contains("VARIANT=superloop") {
            super::FwKind::Superloop
        } else if self.build_cmd.contains("VARIANT=embassy") {
            super::FwKind::Embassy
        } else {
            super::FwKind::Rtos
        }
    }

    /// Build command and ELF path for one variant: (command, ELF relative to the project).
    pub fn kind_build(&self, kind: super::FwKind) -> (String, String) {
        match kind {
            super::FwKind::Rtos => self.variant_build(false),
            super::FwKind::Superloop => self.variant_build(true),
            super::FwKind::Embassy => {
                let (base, _) = self.variant_build(false);
                (format!("{base} VARIANT=embassy"), format!("build/embassy/{}", self.board.profile().elf))
            }
        }
    }

    /// Build command and ELF path for one of the C variants.
    pub fn variant_build(&self, superloop: bool) -> (String, String) {
        let base: Vec<&str> = self.build_cmd.split_whitespace().filter(|w| !w.starts_with("VARIANT=")).collect();
        let mut cmd = base.join(" ");
        if cmd.is_empty() {
            cmd = "make -j8".into();
        }
        if superloop {
            cmd.push_str(" VARIANT=superloop");
            (cmd, format!("build/superloop/{}", self.board.profile().elf))
        } else {
            (cmd, String::new())
        }
    }

    pub fn add_run(&mut self, r: Run) {
        self.history.push(r);
        let n = self.history.len();
        if n > HISTORY_MAX {
            self.history.drain(..n - HISTORY_MAX);
        }
    }

    /// Editor to open on a stop, or `None` when following is off or no editor is found.
    pub fn editor(&self) -> Option<super::editor::Editor> {
        self.editor_follow.then(|| self.editor_launcher()).flatten()
    }

    pub fn editor_launcher(&self) -> Option<super::editor::Editor> {
        super::editor::resolve(self.editor_kind, &self.editor_cmd)
    }
}

/// Full path of a tool given by bare name (`openocd`, `arm-none-eabi-objdump`).
/// An app started from Finder or the Dock gets PATH=/usr/bin:/bin:/usr/sbin:/sbin,
/// so the Homebrew prefixes are searched after PATH. Unknown → the name unchanged.
pub fn find_tool(name: &str) -> PathBuf {
    let given = Path::new(name);
    if name.is_empty() || given.components().count() > 1 {
        return given.to_path_buf();
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|v| std::env::split_paths(&v).collect()).unwrap_or_default();
    if !cfg!(windows) {
        dirs.push("/opt/homebrew/bin".into());
        dirs.push("/usr/local/bin".into());
    }
    let file = if cfg!(windows) && given.extension().is_none() { format!("{name}.exe") } else { name.to_string() };
    dirs.iter().map(|d| d.join(&file)).find(|p| p.is_file()).unwrap_or_else(|| given.to_path_buf())
}

/// Cursor's command-line launcher. An app started from the Dock or Explorer does not
/// inherit the shell PATH, so the install locations are checked first.
pub fn find_cursor() -> Option<String> {
    let mut cands: Vec<PathBuf> = vec![];
    if cfg!(target_os = "macos") {
        cands.push("/Applications/Cursor.app/Contents/Resources/app/bin/cursor".into());
        if let Some(h) = dirs::home_dir() {
            cands.push(h.join("Applications/Cursor.app/Contents/Resources/app/bin/cursor"));
        }
        cands.push("/usr/local/bin/cursor".into());
        cands.push("/opt/homebrew/bin/cursor".into());
    } else if cfg!(windows) {
        if let Some(d) = dirs::data_local_dir() {
            cands.push(d.join(r"Programs\cursor\resources\app\bin\cursor.cmd"));
        }
    } else {
        cands.push("/usr/bin/cursor".into());
        cands.push("/usr/local/bin/cursor".into());
        cands.push("/opt/cursor/resources/app/bin/cursor".into());
    }
    cands.into_iter().find(|p| p.is_file()).map(|p| p.to_string_lossy().into_owned())
}

/// The firmware repo of `board`: has Core/ and the board's linker script.
fn is_project_of(dir: &Path, board: BoardId) -> bool {
    dir.join("Core").is_dir() && dir.join(board.profile().marker).is_file()
}

/// Board of a firmware project folder, by its linker script.
pub fn board_of(dir: &Path) -> Option<BoardId> {
    BoardId::ALL.into_iter().find(|b| is_project_of(dir, *b))
}

/// Firmware projects of every board next to `near` and in ~/Project/ProjectSTM.
pub fn find_projects(near: &str) -> Vec<(String, BoardId)> {
    let mut roots: Vec<PathBuf> = vec![];
    roots.extend(Path::new(near).parent().map(Path::to_path_buf));
    let own = default_project_dir();
    roots.extend(Path::new(&own).parent().map(Path::to_path_buf));
    if let Some(h) = dirs::home_dir() {
        roots.push(h.join("Project").join("ProjectSTM"));
    }
    let mut out: Vec<(String, BoardId)> = vec![];
    for r in roots {
        let Ok(rd) = std::fs::read_dir(&r) else { continue };
        for e in rd.flatten() {
            let p = e.path().canonicalize().unwrap_or_else(|_| e.path());
            if let Some(b) = board_of(&p) {
                let d = p.to_string_lossy().into_owned();
                if !out.iter().any(|(x, _)| *x == d) {
                    out.push((d, b));
                }
            }
        }
    }
    out.sort_by(|x, y| x.0.cmp(&y.0));
    out
}

/// Firmware project of `board`: the studio's own repo, a sibling of `near`
/// (…/ProjectSTM/F103C8T ↔ …/ProjectSTM/F411CE) or ~/Project/ProjectSTM/*.
pub fn guess_project(board: BoardId, near: &str) -> String {
    let mut roots: Vec<PathBuf> = vec![];
    let own = default_project_dir();
    if !own.is_empty() {
        if is_project_of(Path::new(&own), board) {
            return own;
        }
        roots.extend(Path::new(&own).parent().map(Path::to_path_buf));
    }
    roots.extend(Path::new(near).parent().map(Path::to_path_buf));
    if let Some(h) = dirs::home_dir() {
        roots.push(h.join("Project").join("ProjectSTM"));
    }
    for r in roots {
        let Ok(rd) = std::fs::read_dir(&r) else { continue };
        let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| is_project_of(p, board)).collect();
        dirs.sort();
        if let Some(d) = dirs.into_iter().next() {
            return d.canonicalize().unwrap_or(d).to_string_lossy().into_owned();
        }
    }
    String::new()
}

/// The studio lives in `<project>/studio`: use the parent when it looks like the firmware.
fn default_project_dir() -> String {
    let mut cands: Vec<PathBuf> = vec![];
    if let Ok(cwd) = std::env::current_dir() {
        cands.push(cwd.clone());
        if let Some(p) = cwd.parent() {
            cands.push(p.to_path_buf());
        }
    }
    cands.push(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/..")));
    for c in cands {
        if c.join("Core/Src/main.c").exists() {
            return c.canonicalize().unwrap_or(c).to_string_lossy().to_string();
        }
    }
    String::new()
}

/// CubeIDE's `Debug/` makefile is not in the repo. The root Makefile writes `build/primGPT.elf`.
pub fn build_cmd_for(project: &std::path::Path, saved: &str) -> String {
    let legacy = saved == "make -C Debug all -j8";
    let debug_mk = project.join("Debug").join("makefile").is_file() || project.join("Debug").join("Makefile").is_file();
    if legacy && project.join("Makefile").is_file() && !debug_mk {
        "make -j8".into()
    } else {
        saved.to_string()
    }
}

/// `make` and `arm-none-eabi-gcc` shipped with STM32CubeIDE, for a GUI that has neither on PATH.
pub fn cube_toolchain_path() -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let mut make_bin = None;
    let mut gcc_bin = None;
    let Ok(st) = std::fs::read_dir(r"C:\ST") else { return None };
    for ide in st.flatten() {
        let plugins = ide.path().join("STM32CubeIDE").join("plugins");
        let Ok(rd) = std::fs::read_dir(&plugins) else { continue };
        for ent in rd.flatten() {
            let name = ent.file_name();
            let name = name.to_string_lossy();
            let bin = ent.path().join("tools").join("bin");
            if name.starts_with("com.st.stm32cube.ide.mcu.externaltools.make.win32") && bin.join("make.exe").is_file() {
                make_bin = Some(bin);
            } else if name.starts_with("com.st.stm32cube.ide.mcu.externaltools.gnu-tools-for-stm32")
                && bin.join("arm-none-eabi-gcc.exe").is_file()
            {
                gcc_bin = Some(bin);
            }
        }
    }
    match (make_bin, gcc_bin) {
        (Some(m), Some(g)) => Some(format!("{};{}", m.display(), g.display())),
        (Some(m), None) => Some(m.display().to_string()),
        (None, Some(g)) => Some(g.display().to_string()),
        (None, None) => None,
    }
}

fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("pill-studio").join("config.json"))
}

/// Settings of the studio before it was renamed (F103 Studio ≤ 0.1.12).
fn old_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("f103-studio").join("config.json"))
}

impl Config {
    pub fn load() -> Config {
        let mut c: Config = path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .or_else(|| old_path().and_then(|p| std::fs::read_to_string(p).ok()))
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        c.ocd = c.ocd.for_this_machine();
        boards::set(c.board);
        if !is_project_of(Path::new(&c.project_dir), c.board) {
            let g = guess_project(c.board, &c.project_dir);
            if !g.is_empty() || c.project_dir.is_empty() || !Path::new(&c.project_dir).join("Core").exists() {
                c.project_dir = g;
            }
        }
        c.build_cmd = build_cmd_for(std::path::Path::new(&c.project_dir), &c.build_cmd);
        if c.recent.is_empty() {
            // first start with the project list: the other boards' projects, then this one on top
            for (key, s) in &c.slots {
                if let Some(b) = BoardId::ALL.into_iter().find(|b| b.key() == key) {
                    if is_project_of(Path::new(&s.project_dir), b) {
                        c.recent.push(Recent { dir: s.project_dir.clone(), board: b, build_cmd: s.build_cmd.clone(), used: 0 });
                    }
                }
            }
            c.touch_project();
        }
        c
    }
    pub fn save(&self) {
        if let Some(p) = path() {
            let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
            let _ = std::fs::write(p, serde_json::to_string_pretty(self).unwrap_or_default());
        }
    }
    pub fn python(&self) -> PathBuf {
        let root = PathBuf::from(&self.project_dir);
        if cfg!(windows) {
            root.join(".venv/Scripts/python.exe")
        } else {
            root.join(".venv/bin/python")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_build_command() {
        let mut c = Config { build_cmd: "make -j8".into(), ..Config::default() };
        assert_eq!(c.variant_build(true), ("make -j8 VARIANT=superloop".into(), "build/superloop/primGPT.elf".into()));
        c.build_cmd = "make -j8 VARIANT=superloop".into();
        assert_eq!(c.build_kind(), crate::core::FwKind::Superloop);
        assert_eq!(
            c.kind_build(crate::core::FwKind::Embassy),
            ("make -j8 VARIANT=embassy".into(), "build/embassy/primGPT.elf".into())
        );
        assert_eq!(c.variant_build(false), ("make -j8".into(), String::new()));
        assert_eq!(c.variant_build(true).0, "make -j8 VARIANT=superloop");
    }

    #[test]
    fn black_variants_keep_their_own_elf_when_switching() {
        use crate::core::FwKind;
        let mut c = Config { board: BoardId::BlackPill, build_cmd: "make -j8 VARIANT=embassy".into(), ..Config::default() };
        for (kind, cmd, path) in [
            (FwKind::Superloop, "make -j8 VARIANT=superloop", "build/superloop/primGPT_F411.elf"),
            (FwKind::Embassy, "make -j8 VARIANT=embassy", "build/embassy/primGPT_F411.elf"),
            (FwKind::Rtos, "make -j8", ""),
        ] {
            let (new_cmd, new_path) = c.kind_build(kind);
            assert_eq!((new_cmd.as_str(), new_path.as_str()), (cmd, path));
            c.build_cmd = new_cmd;
            assert_eq!(c.build_kind(), kind);
        }
    }

    #[test]
    fn variant_elf_follows_build_command_when_none_is_saved() {
        let mut c = Config { project_dir: "/p".into(), board: BoardId::BlackPill, build_cmd: "make -j8 VARIANT=superloop".into(), ..Config::default() };
        let elf = BoardId::BlackPill.profile().elf;
        assert_eq!(c.elf_override(), Some(PathBuf::from(format!("/p/build/superloop/{elf}"))));
        c.build_cmd = "make -j8".into();
        assert_eq!(c.elf_override(), None);
        c.projects.insert("/p".into(), ProjectOptions { elf: "Debug/x.elf".into(), ..Default::default() });
        assert_eq!(c.elf_override(), Some(PathBuf::from("/p/Debug/x.elf")));
    }

    #[test]
    fn editor_follow_defaults_off_and_respects_saved_preference() {
        let saved = |json| serde_json::from_str::<Config>(json).unwrap();
        assert_eq!(saved(r#"{"editor_cmd":"cursor"}"#).editor(), None);
        assert_eq!(saved(r#"{"editor_cmd":"cursor","editor_follow":true}"#).editor().map(|e| e.template), Some("cursor".into()));
        assert!(saved("{}").trust_enabled);
    }

    #[test]
    fn uart_tools_are_selected_per_firmware_project() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let prim = root.to_string_lossy().into_owned();
        let generic = root.join("Core").to_string_lossy().into_owned();
        let mut cfg = Config { project_dir: prim.clone(), ..Config::default() };
        assert_eq!(cfg.firmware_profile(), FirmwareProfile::PrimGpt);
        cfg.project_dir = generic;
        assert_eq!(cfg.firmware_profile(), FirmwareProfile::Swd);
        cfg.projects.insert(prim.clone(), ProjectOptions {
            profile: Some(FirmwareProfile::Swd),
            elf: "Release/field-test.elf".into(),
        });
        assert!(cfg.elf_override().is_none());
        cfg.project_dir = prim;
        let cfg: Config = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(cfg.firmware_profile(), FirmwareProfile::Swd);
        assert_eq!(cfg.elf_override(), Some(root.join("Release/field-test.elf")));
    }

    #[test]
    fn pll_bridge_boards_are_projects() {
        // PLL Studio opens firmware/bridge/<board> here with --project
        let Some(h) = dirs::home_dir() else { return };
        for (name, id) in [("blackpill", BoardId::BlackPill), ("bluepill", BoardId::BluePill)] {
            let dir = h.join("Project/PLL-Studio/firmware/bridge").join(name);
            if !dir.is_dir() {
                return;
            }
            assert_eq!(board_of(&dir), Some(id), "{name}");
            let mut c = Config::default();
            c.use_project(&dir.to_string_lossy()).unwrap();
            assert_eq!(c.board, id);
            assert_eq!(c.firmware_profile(), FirmwareProfile::Swd);
        }
    }

    #[test]
    fn projects_switch_board_and_keep_recent() {
        let root = std::env::temp_dir().join(format!("pill-proj-{}", std::process::id()));
        let mk = |name: &str, b: BoardId| {
            let d = root.join(name);
            std::fs::create_dir_all(d.join("Core")).unwrap();
            std::fs::write(d.join(b.profile().marker), "").unwrap();
            d.canonicalize().unwrap().to_string_lossy().into_owned()
        };
        let a = mk("a", BoardId::BluePill);
        let b = mk("b", BoardId::BlackPill);
        let mut c = Config { project_dir: a.clone(), ..Default::default() };
        assert_eq!(c.use_project(&b), Ok(true));
        assert_eq!((c.board, c.project_dir.as_str()), (BoardId::BlackPill, b.as_str()));
        assert_eq!(c.use_project(&a), Ok(true));
        assert_eq!(c.recent.iter().map(|r| r.dir.as_str()).collect::<Vec<_>>(), [a.as_str(), b.as_str()]);
        assert!(c.use_project(root.to_str().unwrap()).is_err());
        assert!(find_projects(&a).iter().any(|(d, x)| *d == b && *x == BoardId::BlackPill));
        for i in 0..70 {
            c.add_run(Run { t: i, dir: a.clone(), board: c.board, what: "Сборка".into(), ok: true, secs: 1.0, git: String::new() });
        }
        assert_eq!(c.history.len(), HISTORY_MAX);
        assert_eq!(c.history.last().unwrap().t, 69);
        let _ = std::fs::remove_dir_all(&root);
        boards::set(BoardId::BluePill);
    }

    #[test]
    fn find_tool_keeps_paths_and_resolves_names() {
        assert_eq!(find_tool("/x/openocd"), PathBuf::from("/x/openocd"));
        assert_eq!(find_tool("no-such-tool-xyz"), PathBuf::from("no-such-tool-xyz"));
        if cfg!(unix) {
            assert!(find_tool("sh").is_absolute());
        }
    }

    #[test]
    fn board_switch_keeps_each_boards_ports() {
        let mut c = Config { proto_port: "/dev/a".into(), ..Config::default() };
        c.switch_board(BoardId::BlackPill);
        assert_eq!(c.board, BoardId::BlackPill);
        assert_eq!(c.proto_port, "");
        c.proto_port = "/dev/b".into();
        c.switch_board(BoardId::BluePill);
        assert_eq!(c.proto_port, "/dev/a");
        c.switch_board(BoardId::BlackPill);
        assert_eq!(c.proto_port, "/dev/b");
        boards::set(BoardId::BluePill);
    }

    #[test]
    fn missing_debug_dir_uses_root_makefile() {
        let root = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/.."));
        let cmd = build_cmd_for(&root, "make -C Debug all -j8");
        if root.join("Makefile").is_file() && !root.join("Debug/makefile").is_file() {
            assert_eq!(cmd, "make -j8");
        }
        assert_eq!(build_cmd_for(&root, "make -j4"), "make -j4");
    }
}

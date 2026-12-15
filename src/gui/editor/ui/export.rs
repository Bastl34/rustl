use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egui::{Color32, RichText, TextStyle};
use web_time::Instant;

use crate::gui::editor::editor_state::EditorState;
use crate::helper::concurrency::thread::spawn_thread;
use crate::helper::file::open_with_default_app;
use crate::helper::generic::engine_root;
use crate::state::project::project::ProjectExportDirs;
use crate::state::state::State;

// runs scripts/build.mjs (needs node and the repo next to the editor)
const BUILD_SCRIPT: &str = "scripts/build.mjs";

const COLOR_ERROR: Color32 = Color32::from_rgb(235, 100, 100);
const COLOR_ERROR_DETAIL: Color32 = Color32::from_rgb(200, 140, 140);
const COLOR_WARNING: Color32 = Color32::from_rgb(235, 180, 80);
const COLOR_WARNING_DETAIL: Color32 = Color32::from_rgb(200, 175, 130);
const COLOR_SUCCESS: Color32 = Color32::from_rgb(110, 195, 120);
const COLOR_INFO: Color32 = Color32::from_rgb(120, 170, 235);

#[derive(Clone, Copy, PartialEq)]
pub enum ExportPlatform
{
    Web,
    Windows,
    Linux,
    Mac,
}

impl ExportPlatform
{
    pub const ALL: [ExportPlatform; 4] = [ExportPlatform::Web, ExportPlatform::Windows, ExportPlatform::Linux, ExportPlatform::Mac];

    pub fn name(&self) -> &'static str
    {
        match self
        {
            ExportPlatform::Web => "Web",
            ExportPlatform::Windows => "Windows",
            ExportPlatform::Linux => "Linux",
            ExportPlatform::Mac => "Mac",
        }
    }

    fn arg(&self) -> &'static str
    {
        match self
        {
            ExportPlatform::Web => "web",
            ExportPlatform::Windows => "windows",
            ExportPlatform::Linux => "linux",
            ExportPlatform::Mac => "mac",
        }
    }

    pub fn export_dir<'a>(&self, dirs: &'a mut ProjectExportDirs) -> &'a mut String
    {
        match self
        {
            ExportPlatform::Web => &mut dirs.web,
            ExportPlatform::Windows => &mut dirs.windows,
            ExportPlatform::Linux => &mut dirs.linux,
            ExportPlatform::Mac => &mut dirs.mac,
        }
    }

    // native builds have to run on their own platform
    pub fn supported(&self) -> bool
    {
        match self
        {
            ExportPlatform::Web => true,
            ExportPlatform::Windows => cfg!(target_os = "windows"),
            ExportPlatform::Linux => cfg!(target_os = "linux"),
            ExportPlatform::Mac => cfg!(target_os = "macos"),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum ExportStatus
{
    Idle,
    Running,
    Success,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, PartialEq)]
enum LineKind
{
    Normal,
    Info,
    Success,
    Warning,
    WarningDetail,
    Error,
    ErrorDetail,
}

impl LineKind
{
    fn color(&self) -> Option<Color32>
    {
        match self
        {
            LineKind::Normal => None,
            LineKind::Info => Some(COLOR_INFO),
            LineKind::Success => Some(COLOR_SUCCESS),
            LineKind::Warning => Some(COLOR_WARNING),
            LineKind::WarningDetail => Some(COLOR_WARNING_DETAIL),
            LineKind::Error => Some(COLOR_ERROR),
            LineKind::ErrorDetail => Some(COLOR_ERROR_DETAIL),
        }
    }

    fn is_problem(&self) -> bool
    {
        matches!(self, LineKind::Warning | LineKind::WarningDetail | LineKind::Error | LineKind::ErrorDetail)
    }
}

struct LogLine
{
    text: String,
    kind: LineKind,
}

// filled by the reader threads
struct ExportRun
{
    log: Vec<LogLine>,
    status: ExportStatus,
    cancel_requested: bool,
    block: LineKind, // kind of the current compiler diagnostic, its following lines belong to it
    errors: usize,
    warnings: usize,
    duration: Option<Duration>,
}

impl ExportRun
{
    fn new() -> Self
    {
        Self { log: vec![], status: ExportStatus::Idle, cancel_requested: false, block: LineKind::Normal, errors: 0, warnings: 0, duration: None }
    }

    fn push(&mut self, kind: LineKind, text: String)
    {
        self.log.push(LogLine { text, kind });
    }

    fn add_output(&mut self, raw: &str)
    {
        let text = strip_ansi(raw).trim_end().to_string();
        let trimmed = text.trim_start();
        let lower = trimmed.to_lowercase();

        let kind = if is_header(&lower, "error") || lower.contains("panicked at")
        {
            // summary lines repeat errors that were already counted
            if !lower.starts_with("error: could not compile") && !(self.errors > 0 && lower.starts_with("error:") && lower.ends_with(" failed"))
            {
                self.errors += 1;
            }
            self.block = LineKind::ErrorDetail;
            LineKind::Error
        }
        else if is_header(&lower, "warning") || lower.starts_with("warn:")
        {
            if !lower.contains(" generated ")
            {
                self.warnings += 1;
            }
            self.block = LineKind::WarningDetail;
            LineKind::Warning
        }
        else if trimmed.is_empty() || is_cargo_status(&text)
        {
            self.block = LineKind::Normal;
            LineKind::Normal
        }
        else if self.block != LineKind::Normal
        {
            self.block
        }
        else if lower.contains(" build ready")
        {
            LineKind::Success
        }
        else if lower.starts_with("[info]") || lower.starts_with("packaged ")
        {
            LineKind::Info
        }
        else
        {
            LineKind::Normal
        };

        self.push(kind, text);
    }
}

pub struct ExportDialog
{
    pub open: bool,
    pub platform: ExportPlatform,
    pub dev: bool,
    pub zip: bool,
    pub dmg: bool,
    pub steam_zip: bool,
    pub problems_only: bool,

    status_bar_height: f32,

    run: Arc<Mutex<ExportRun>>,
    pid: Option<u32>,
    started: Option<Instant>,
    target_dir: Option<PathBuf>,
    zip_path: Option<PathBuf>,
    steam_zip_path: Option<PathBuf>,
}

impl ExportDialog
{
    pub fn new() -> Self
    {
        Self
        {
            open: false,
            platform: ExportPlatform::Web,
            dev: false,
            zip: false,
            dmg: false,
            steam_zip: false,
            problems_only: false,
            status_bar_height: 30.0,
            run: Arc::new(Mutex::new(ExportRun::new())),
            pid: None,
            started: None,
            target_dir: None,
            zip_path: None,
            steam_zip_path: None,
        }
    }

    pub fn status(&self) -> ExportStatus
    {
        self.run.lock().unwrap().status
    }

    pub fn show(&mut self, platform: ExportPlatform)
    {
        if self.status() != ExportStatus::Running
        {
            self.platform = platform;
        }
        self.open = true;
    }

    fn start(&mut self, project_path: &str, out_dir: &str, zip_name: Option<String>, dmg_name: Option<String>, steam_zip_path: Option<PathBuf>)
    {
        let root = repo_root();

        // Steam zip: a fresh build folder of its own, removed again after zipping - only the zip stays
        let staging = steam_zip_path.is_some().then(|| root.join("target").join("export_steam").join(self.platform.arg()));
        if let Some(dir) = &staging
        {
            let _ = std::fs::remove_dir_all(dir);
        }

        let target_dir = match (&staging, out_dir.trim())
        {
            (Some(dir), _) => dir.clone(),
            (None, "") => root.join("dist").join(self.platform.arg()),
            (None, dir) => root.join(dir),
        };

        // next to the build folder, not inside it
        let zip_path = match steam_zip_path
        {
            Some(path) => Some(path),
            None => zip_name.map(|name| target_dir.parent().unwrap_or(&target_dir).join(name)),
        };
        let dmg_path = dmg_name.filter(|_| staging.is_none()).map(|name| target_dir.parent().unwrap_or(&target_dir).join(name));

        let mut args = vec![BUILD_SCRIPT.to_string(), format!("--platform={}", self.platform.arg())];
        if self.dev
        {
            args.push("--dev".to_string());
        }
        if staging.is_some() || !out_dir.trim().is_empty()
        {
            args.push(format!("--out={}", target_dir.display()));
        }
        args.push(project_path.to_string());

        {
            let mut run = self.run.lock().unwrap();
            *run = ExportRun::new();
            run.status = ExportStatus::Running;
            if let Some(dir) = &staging
            {
                run.push(LineKind::Info, format!("Steam zip: built in {} (removed afterwards)", dir.display()));
            }
            run.push(LineKind::Info, format!("> node {}", args.iter().map(|arg| if arg.contains(' ') { format!("\"{}\"", arg) } else { arg.clone() }).collect::<Vec<_>>().join(" ")));
        }

        self.started = Some(Instant::now());
        // "Open Folder": the build folder, for the Steam zip the folder of the zip
        self.target_dir = match (&staging, &zip_path)
        {
            (Some(_), Some(zip)) => zip.parent().map(Path::to_path_buf),
            _ => Some(target_dir.clone()),
        };
        self.zip_path = zip_path.clone();
        self.pid = None;

        // scripts/build.mjs drops the build env of the editor itself (RUSTFLAGS of cargo dev, ...)
        let mut command = Command::new("node");
        command.args(&args)
            .current_dir(&root)
            .env("CARGO_TERM_COLOR", "never")
            .env("NO_COLOR", "1")
            .env("FORCE_COLOR", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        // own process group, so cancel also reaches cargo
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }

        let mut child = match command.spawn()
        {
            Ok(child) => child,
            Err(err) =>
            {
                let mut run = self.run.lock().unwrap();
                run.add_output(&format!("error: failed to start node: {} - is node.js installed and in PATH?", err));
                run.status = ExportStatus::Failed;
                return;
            }
        };

        self.pid = Some(child.id());

        let stdout = child.stdout.take().map(|stdout| read_lines(stdout, self.run.clone()));
        let stderr = child.stderr.take().map(|stderr| read_lines(stderr, self.run.clone()));

        let run = self.run.clone();
        let started = Instant::now();
        spawn_thread(move ||
        {
            // all output first, then the final status
            for reader in [stdout, stderr].into_iter().flatten()
            {
                let _ = reader.join();
            }

            let result = child.wait();

            let built = matches!(&result, Ok(status) if status.success()) && !run.lock().unwrap().cancel_requested;

            // (kind, file, result) of the packages built from the target folder
            let mut packages = vec![];
            if built
            {
                if let Some(zip_path) = &zip_path
                {
                    run.lock().unwrap().push(LineKind::Info, format!("zipping to {}", zip_path.display()));
                    packages.push(("zip", zip_path.clone(), write_zip(&target_dir, zip_path, staging.is_some(), &run)));
                }
                if let Some(dmg_path) = &dmg_path
                {
                    run.lock().unwrap().push(LineKind::Info, format!("creating disk image {}", dmg_path.display()));
                    packages.push(("dmg", dmg_path.clone(), write_dmg(&target_dir, dmg_path, &run)));
                }
            }

            if let Some(dir) = &staging
            {
                let _ = std::fs::remove_dir_all(dir);
            }

            let mut run = run.lock().unwrap();
            run.duration = Some(started.elapsed());
            run.status = if run.cancel_requested
            {
                run.push(LineKind::Warning, "export cancelled".to_string());
                ExportStatus::Cancelled
            }
            else
            {
                match result
                {
                    Ok(status) if status.success() =>
                    {
                        let mut failed = false;
                        for (kind, path, result) in packages
                        {
                            match result
                            {
                                Ok(()) => run.push(LineKind::Success, format!("{} ready: {}", kind, path.display())),
                                Err(err) =>
                                {
                                    run.push(LineKind::Error, format!("{} failed: {}", kind, err));
                                    failed = true;
                                }
                            }
                        }
                        if failed { ExportStatus::Failed } else { ExportStatus::Success }
                    },
                    Ok(status) =>
                    {
                        run.push(LineKind::Error, format!("export failed ({})", status));
                        ExportStatus::Failed
                    },
                    Err(err) =>
                    {
                        run.push(LineKind::Error, format!("export failed: {}", err));
                        ExportStatus::Failed
                    }
                }
            };
        });
    }

    fn cancel(&mut self)
    {
        let Some(pid) = self.pid else { return; };
        self.run.lock().unwrap().cancel_requested = true;

        // node runs cargo synchronously - the whole process tree has to go
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            let _ = Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).creation_flags(0x08000000).output();
        }

        #[cfg(unix)]
        {
            let _ = Command::new("kill").args(["-TERM", &format!("-{}", pid)]).output();
        }
    }
}

fn read_lines<R: Read + Send + 'static>(reader: R, run: Arc<Mutex<ExportRun>>) -> std::thread::JoinHandle<()>
{
    spawn_thread(move ||
    {
        let mut reader = BufReader::new(reader);
        let mut buffer = vec![];

        loop
        {
            buffer.clear();
            match reader.read_until(b'\n', &mut buffer)
            {
                Ok(0) | Err(_) => break,
                Ok(_) =>
                {
                    let text = String::from_utf8_lossy(&buffer);
                    let mut run = run.lock().unwrap();

                    // progress output rewrites the line with \r
                    for line in text.trim_end_matches(['\n', '\r']).split('\r')
                    {
                        run.add_output(line);
                    }
                }
            }
        }
    })
}

// <name>_<version>_<platform>.<extension> - the name like the build script (project name, else the file name)
fn package_file_name(name: &str, version: &str, platform: ExportPlatform, project_path: &str, extension: &str) -> String
{
    let name = match name.trim()
    {
        "" | "Untitled" => Path::new(project_path).file_stem().map(|stem| stem.to_string_lossy().to_string()).unwrap_or_default(),
        name => name.to_string(),
    };
    let file = format!("{}_{}_{}", name, version.trim(), platform.arg());
    let file: String = file.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    format!("{}.{}", file, extension)
}

// <name>_<version>_<platform>_steam.zip
fn steam_zip_file_name(name: &str, version: &str, platform: ExportPlatform, project_path: &str) -> String
{
    let zip = package_file_name(name, version, platform, project_path, "zip");
    format!("{}_steam.zip", zip.trim_end_matches(".zip"))
}

// the files of the build folder below a folder named like the zip (flat: at the top, Steam takes the zip as the depot), a partial zip is removed again
fn write_zip(dir: &Path, zip_path: &Path, flat: bool, run: &Arc<Mutex<ExportRun>>) -> anyhow::Result<()>
{
    let result = pack_zip(dir, zip_path, flat, run);
    if result.is_err()
    {
        let _ = std::fs::remove_file(zip_path);
    }
    result
}

fn pack_zip(dir: &Path, zip_path: &Path, flat: bool, run: &Arc<Mutex<ExportRun>>) -> anyhow::Result<()>
{
    let root = zip_path.file_stem().map(|stem| stem.to_string_lossy().to_string()).unwrap_or_default();

    let mut files = vec![];
    collect_files(dir, &mut files)?;

    if let Some(parent) = zip_path.parent()
    {
        std::fs::create_dir_all(parent)?;
    }

    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let mut writer = zip::ZipWriter::new(std::fs::File::create(zip_path)?);

    for file in files
    {
        if run.lock().unwrap().cancel_requested
        {
            anyhow::bail!("cancelled");
        }

        if file == zip_path || is_system_file(&file)
        {
            continue;
        }

        let relative: Vec<String> = file.strip_prefix(dir)?.components().map(|part| part.as_os_str().to_string_lossy().to_string()).collect();

        // keeps the executable bit of linux/mac builds
        #[cfg(unix)]
        let options = { use std::os::unix::fs::PermissionsExt; options.unix_permissions(std::fs::metadata(&file)?.permissions().mode()) };

        let name = relative.join("/");
        writer.start_file(if flat { name } else { format!("{}/{}", root, name) }, options)?;
        std::io::copy(&mut std::fs::File::open(&file)?, &mut writer)?;
    }

    writer.finish()?;
    Ok(())
}

// mac: a compressed disk image with the build folder (the .app) and a link to /Applications to drag it there - hdiutil comes with macOS
fn write_dmg(dir: &Path, dmg_path: &Path, run: &Arc<Mutex<ExportRun>>) -> anyhow::Result<()>
{
    // staged outside the build folder, the link to /Applications would end up in the next zip otherwise
    let staging = std::env::temp_dir().join(format!("rustl_dmg_{}", std::process::id()));
    let result = pack_dmg(dir, &staging, dmg_path, run);
    let _ = std::fs::remove_dir_all(&staging);
    if result.is_err()
    {
        let _ = std::fs::remove_file(dmg_path);
    }
    result
}

fn pack_dmg(dir: &Path, staging: &Path, dmg_path: &Path, run: &Arc<Mutex<ExportRun>>) -> anyhow::Result<()>
{
    let volume = dmg_path.file_stem().map(|stem| stem.to_string_lossy().to_string()).unwrap_or_default();

    let _ = std::fs::remove_dir_all(staging);
    std::fs::create_dir_all(staging)?;

    // ditto keeps the bundle as it is (permissions, symlinks, extended attributes)
    run_tool(Command::new("ditto").arg(dir).arg(staging))?;

    let mut files = vec![];
    collect_files(staging, &mut files)?;
    for file in files.iter().filter(|file| is_system_file(file))
    {
        std::fs::remove_file(file)?;
    }

    #[cfg(unix)]
    std::os::unix::fs::symlink("/Applications", staging.join("Applications"))?;

    if run.lock().unwrap().cancel_requested
    {
        anyhow::bail!("cancelled");
    }

    run_tool(Command::new("hdiutil").args(["create", "-volname", &volume, "-fs", "HFS+", "-format", "UDZO", "-ov", "-srcfolder"]).arg(staging).arg(dmg_path))
}

fn run_tool(command: &mut Command) -> anyhow::Result<()>
{
    let name = command.get_program().to_string_lossy().to_string();
    let output = command.stdin(Stdio::null()).output().map_err(|err| anyhow::anyhow!("failed to start {}: {}", name, err))?;
    if !output.status.success()
    {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("{} ({}): {}", name, output.status, stderr.trim());
    }
    Ok(())
}

// written by the file browser into the build folder (Finder, Explorer) - nothing of the build
fn is_system_file(file: &Path) -> bool
{
    let name = file.file_name().map(|name| name.to_string_lossy().to_lowercase()).unwrap_or_default();
    name == ".ds_store" || name.starts_with("._") || name == "thumbs.db" || name == "desktop.ini"
}

fn collect_files(dir: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()>
{
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries
    {
        if entry.file_type()?.is_dir()
        {
            collect_files(&entry.path(), files)?;
        }
        else
        {
            files.push(entry.path());
        }
    }

    Ok(())
}

// the editor is started from the repo root (like data/editor_settings.json), the manifest dir is the fallback
fn repo_root() -> PathBuf
{
    if let Ok(dir) = std::env::current_dir()
    {
        if dir.join(BUILD_SCRIPT).exists()
        {
            return dir;
        }
    }

    engine_root()
}

// "error: ...", "error[E0308]: ..."
fn is_header(lower: &str, word: &str) -> bool
{
    lower.strip_prefix(word).is_some_and(|rest| rest.starts_with(':') || rest.starts_with('['))
}

// "   Compiling rustl ...", "    Finished ..." end a diagnostic
fn is_cargo_status(text: &str) -> bool
{
    let trimmed = text.trim_start();
    let word = trimmed.split(' ').next().unwrap_or("");
    text.len() != trimmed.len() && matches!(word, "Compiling" | "Checking" | "Finished" | "Building" | "Running" | "Fresh" | "Downloading" | "Downloaded" | "Updating" | "Locking" | "Adding" | "Blocking")
}

fn strip_ansi(text: &str) -> String
{
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next()
    {
        if c == '\u{1b}'
        {
            if chars.peek() == Some(&'[')
            {
                chars.next();
                while let Some(c) = chars.next()
                {
                    if ('@'..='~').contains(&c)
                    {
                        break;
                    }
                }
            }
            continue;
        }
        result.push(c);
    }

    result
}

fn format_duration(duration: Duration) -> String
{
    let secs = duration.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}

pub fn create_modal_export(editor_state: &mut EditorState, state: &mut State, ctx: &egui::Context)
{
    let mut open = editor_state.export.open;
    let mut start = false;
    let mut cancel = false;

    let project_path = editor_state.project_path.clone();
    let dialog = &mut editor_state.export;
    let export_dirs = &mut editor_state.project_local.export_dirs;
    let status = dialog.status();
    let running = status == ExportStatus::Running;

    if running
    {
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    egui::Window::new("Export")
        .default_pos(ctx.content_rect().center() - egui::vec2(380.0, 260.0))
        .default_size(egui::vec2(760.0, 520.0))
        .min_width(520.0)
        .min_height(320.0)
        .collapsible(false)
        .resizable(true)
        .open(&mut open)
        .show(ctx, |ui|
    {
        // ********** settings **********
        ui.add_enabled_ui(!running, |ui|
        {
            egui::Grid::new("export_settings").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui|
            {
                ui.label("Platform");
                ui.horizontal(|ui|
                {
                    for platform in ExportPlatform::ALL
                    {
                        let response = ui.add_enabled(platform.supported(), egui::Button::selectable(dialog.platform == platform, platform.name()));
                        let response = if platform.supported() { response } else { response.on_disabled_hover_text(format!("{} builds have to run on {} (cross compiling needs its linker and SDK)", platform.name(), platform.name())) };
                        if response.clicked()
                        {
                            dialog.platform = platform;
                        }
                    }
                });
                ui.end_row();

                if dialog.steam_zip
                {
                    let folder = steam_zip_folder(export_dirs);
                    let zip = folder.join(steam_zip_file_name(&state.project.name, &state.project.version, dialog.platform, project_path.as_deref().unwrap_or("")));
                    ui.label("Zip file");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui|
                    {
                        if ui.button("📁").on_hover_text("open the folder").clicked()
                        {
                            let _ = std::fs::create_dir_all(&folder);
                            open_with_default_app(&folder);
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui|
                        {
                            ui.add(egui::Label::new(RichText::new(zip.display().to_string()).weak()).truncate())
                                .on_hover_text("suggestion - the export asks where to save the zip");
                        });
                    });
                    ui.end_row();
                }
                else
                {
                    ui.label("Target folder");
                    // buttons first from the right, the text field takes exactly the rest (otherwise the window grows every frame)
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui|
                    {
                        let out_dir = dialog.platform.export_dir(export_dirs);

                        if ui.add_enabled(!out_dir.is_empty(), egui::Button::new("✖")).on_hover_text("use dist/").clicked()
                        {
                            out_dir.clear();
                        }

                        if ui.button("📁").on_hover_text("choose folder").clicked()
                        {
                            if let Some(dir) = rfd::FileDialog::new().set_directory(repo_root()).pick_folder()
                            {
                                *out_dir = dir.display().to_string();
                            }
                        }

                        let hint = format!("empty: dist/{}", dialog.platform.arg());
                        ui.add(egui::TextEdit::singleline(out_dir).hint_text(hint).desired_width(ui.available_width()))
                            .on_hover_text("saved per platform with the project, relative paths start at the repo root");
                    });
                    ui.end_row();
                }

                ui.label("Options");
                ui.horizontal(|ui|
                {
                    ui.checkbox(&mut dialog.dev, "Dev build").on_hover_text("faster build, slower app");
                    let project_file = project_path.as_deref().unwrap_or("");
                    let zip_name = package_file_name(&state.project.name, &state.project.version, dialog.platform, project_file, "zip");
                    ui.add_enabled(!dialog.steam_zip, egui::Checkbox::new(&mut dialog.zip, "Create zip")).on_hover_text(format!("packs the build into {} next to the target folder", zip_name));
                    if dialog.platform == ExportPlatform::Mac
                    {
                        let dmg_name = package_file_name(&state.project.name, &state.project.version, dialog.platform, project_file, "dmg");
                        ui.add_enabled(!dialog.steam_zip, egui::Checkbox::new(&mut dialog.dmg, "Create dmg")).on_hover_text(format!("disk image {} with the app and a link to Applications, next to the target folder", dmg_name));
                    }
                    let steam_name = steam_zip_file_name(&state.project.name, &state.project.version, dialog.platform, project_file);
                    ui.checkbox(&mut dialog.steam_zip, "Steam zip").on_hover_text(format!(
                        "only a zip ({}, the export asks where): built in a fresh folder that is removed afterwards, the files at the top of the zip - for the upload on Steamworks", steam_name));
                });
                ui.end_row();

                ui.label("Project");
                match &project_path
                {
                    Some(path) => { ui.add(egui::Label::new(RichText::new(path).weak()).truncate()); },
                    None => { ui.label(RichText::new("not saved yet - it will be saved first").color(COLOR_WARNING)); },
                }
                ui.end_row();
            });
        });

        ui.add_space(6.0);

        let run = dialog.run.lock().unwrap();

        // ********** export button **********
        let can_start = !running;
        let button = egui::Button::new(RichText::new(format!("▶ Export {}", dialog.platform.name())).strong().color(Color32::WHITE))
            .fill(Color32::from_rgb(80, 120, 200))
            .min_size(egui::vec2(120.0, 26.0));
        if ui.add_enabled(can_start, button).on_disabled_hover_text("an export is running").clicked()
        {
            start = true;
        }

        ui.add_space(4.0);

        // ********** log **********
        let rows: Vec<&LogLine> = run.log.iter().filter(|line| !dialog.problems_only || line.kind.is_problem()).collect();
        let row_height = ui.text_style_height(&TextStyle::Monospace);
        let margin = 6.0;

        // the rest of the window minus the status bar (its height from the last frame)
        let log_height = (ui.available_height() - dialog.status_bar_height - 2.0 * margin).max(60.0);

        egui::Frame::new().fill(Color32::from_gray(18)).corner_radius(4.0).inner_margin(margin).show(ui, |ui|
        {
            // show_rows adds the item spacing of this ui to every row - without it here the rows end before the bottom
            ui.spacing_mut().item_spacing.y = 0.0;

            egui::ScrollArea::both()
                .id_salt("export_log")
                .auto_shrink([false, false])
                .max_height(log_height)
                .min_scrolled_height(log_height)
                .stick_to_bottom(true)
                .show_rows(ui, row_height, rows.len(), |ui, range|
            {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);

                for line in &rows[range]
                {
                    let mut text = RichText::new(&line.text).monospace();
                    if let Some(color) = line.kind.color()
                    {
                        text = text.color(color);
                    }
                    if line.kind == LineKind::Error
                    {
                        text = text.strong();
                    }
                    ui.label(text);
                }
            });
        });

        // ********** status bar **********
        let status_bar = ui.vertical(|ui|
        {
            ui.separator();

            ui.horizontal(|ui|
            {
                match run.status
                {
                    ExportStatus::Idle => { ui.label(RichText::new("Ready").weak()); },
                    ExportStatus::Running =>
                    {
                        ui.spinner();
                        let elapsed = dialog.started.map(|started| started.elapsed()).unwrap_or_default();
                        ui.label(format!("Exporting {}... {}", dialog.platform.name(), format_duration(elapsed)));
                    },
                    ExportStatus::Success => { ui.label(RichText::new(format!("✔ Export finished ({})", format_duration(run.duration.unwrap_or_default()))).color(COLOR_SUCCESS).strong()); },
                    ExportStatus::Failed => { ui.label(RichText::new("✖ Export failed").color(COLOR_ERROR).strong()); },
                    ExportStatus::Cancelled => { ui.label(RichText::new("Export cancelled").color(COLOR_WARNING).strong()); },
                }

                if run.status != ExportStatus::Idle
                {
                    ui.separator();

                    let errors = RichText::new(format!("✖ {} errors", run.errors));
                    ui.label(if run.errors > 0 { errors.color(COLOR_ERROR).strong() } else { errors.weak() });

                    let warnings = RichText::new(format!("⚠ {} warnings", run.warnings));
                    ui.label(if run.warnings > 0 { warnings.color(COLOR_WARNING) } else { warnings.weak() });
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui|
                {
                    if ui.add_enabled(!run.log.is_empty(), egui::Button::new("Copy Log")).clicked()
                    {
                        let text = run.log.iter().map(|line| line.text.as_str()).collect::<Vec<_>>().join("\n");
                        ui.ctx().copy_text(text);
                    }

                    ui.checkbox(&mut dialog.problems_only, "Show only errors & warnings").on_hover_text("hides all other log lines");

                    if running
                    {
                        ui.separator();
                        if ui.button("■ Cancel").clicked()
                        {
                            cancel = true;
                        }
                    }
                    else if let (ExportStatus::Success, Some(dir)) = (run.status, &dialog.target_dir)
                    {
                        ui.separator();
                        if ui.button("📁 Open Folder").on_hover_text(dir.display().to_string()).clicked()
                        {
                            open_with_default_app(dir);
                        }
                    }
                });
            });
        });

        dialog.status_bar_height = status_bar.response.rect.height() + ui.spacing().item_spacing.y;
    });

    editor_state.export.open = open;

    if cancel
    {
        editor_state.export.cancel();
    }

    if start && (!editor_state.export.steam_zip || pick_steam_zip(editor_state, state))
    {
        start_export(editor_state, state);
    }
}

// Steam zip: where to save it (save dialog, the folder of the last one), false when cancelled
fn pick_steam_zip(editor_state: &mut EditorState, state: &State) -> bool
{
    let dirs = &mut editor_state.project_local.export_dirs;
    let project_file = editor_state.project_path.as_deref().unwrap_or("");
    let name = steam_zip_file_name(&state.project.name, &state.project.version, editor_state.export.platform, project_file);
    let folder = steam_zip_folder(dirs);
    let _ = std::fs::create_dir_all(&folder);

    let Some(mut path) = rfd::FileDialog::new().set_title("Save Steam zip").set_directory(&folder).set_file_name(&name).add_filter("zip", &["zip"]).save_file() else { return false; };

    // "x_1.0.0_windows_steam" has no .zip yet - with_extension would cut at the version dot
    if !path.to_string_lossy().to_lowercase().ends_with(".zip")
    {
        let mut file = path.into_os_string();
        file.push(".zip");
        path = PathBuf::from(file);
    }

    if let Some(parent) = path.parent()
    {
        dirs.steam_zip = parent.display().to_string();
    }
    editor_state.export.steam_zip_path = Some(path);
    true
}

// the folder of the last Steam zip, else dist/
fn steam_zip_folder(dirs: &ProjectExportDirs) -> PathBuf
{
    match dirs.steam_zip.trim()
    {
        "" => repo_root().join("dist"),
        dir => repo_root().join(dir),
    }
}

// the export packs the saved project file: a saved project asks whether to save it first (Save / Don't Save / Cancel), a new one is saved in any case
fn start_export(editor_state: &mut EditorState, state: &mut State)
{
    if editor_state.project_path.is_some()
    {
        editor_state.show_save_changes_dialog("Export", "Save the project before the export? The export packs the saved project file.", run_export);
        return;
    }

    match crate::gui::editor::editor_project::save_editor_project_with_dialog(editor_state, state, false)
    {
        Some(path) => editor_state.recent_projects.add_and_save(path),
        None =>
        {
            let mut run = editor_state.export.run.lock().unwrap();
            *run = ExportRun::new();
            run.add_output("error: the project was not saved - nothing exported");
            run.status = ExportStatus::Failed;
            return;
        }
    }
    run_export(editor_state, state);
}

fn run_export(editor_state: &mut EditorState, state: &mut State)
{
    if let Some(path) = editor_state.project_path.clone()
    {
        if let Some(build) = bump_build_number(&path)
        {
            state.project.build = build;
        }
        crate::gui::editor::editor_project::save_project_local(editor_state, &path);

        let out_dir = editor_state.export.platform.export_dir(&mut editor_state.project_local.export_dirs).clone();
        let platform = editor_state.export.platform;
        let steam = editor_state.export.steam_zip;
        let zip_name = (editor_state.export.zip && !steam).then(|| package_file_name(&state.project.name, &state.project.version, platform, &path, "zip"));
        let dmg_name = (editor_state.export.dmg && !steam && platform == ExportPlatform::Mac).then(|| package_file_name(&state.project.name, &state.project.version, platform, &path, "dmg"));
        let steam_path = if steam { editor_state.export.steam_zip_path.clone() } else { None };
        editor_state.export.start(&path, &out_dir, zip_name, dmg_name, steam_path);
    }
}

// counts on the build number of the saved project file and changes only that - unsaved and external edits stay as they are
fn bump_build_number(project_file: &str) -> Option<u32>
{
    let mut project = crate::state::project::loader::load_editor_project(project_file)?;
    project.project.build += 1;

    let json = match serde_json::to_string_pretty(&project)
    {
        Ok(json) => json,
        Err(e) => { crate::console_warning!("build number not written, failed to serialize {}: {}", project_file, e); return None; },
    };

    if let Err(e) = std::fs::write(project_file, json)
    {
        crate::console_warning!("build number not written to {}: {}", project_file, e);
        return None;
    }

    Some(project.project.build)
}

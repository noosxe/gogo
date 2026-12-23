//! Lutris script interpretation + bounded execution (design 11 §3).
//!
//! The script is JSON (serde_json only). [`plan`] classifies every step into
//! a [`Step`] (applied) or a [`Skipped`] with a reason; [`execute`] runs
//! applied steps through typed executors only — runtime argv, user-installed
//! winetricks argv, std::fs, and the file downloader. There is no escape
//! hatch to a host shell (`execute` steps are skipped by default, design 11
//! §7). All touched paths are canonicalised and must resolve inside the
//! bundle.

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::error::MacAppError;
use super::installer::run_with_timeout;
use std::process::Command;
use std::time::Duration;

/// One classified installer step.
#[derive(Debug, Clone)]
pub enum Step {
    /// Harvest args from the script's wineexec-of-the-GOG-setup — gogo already
    /// installed the game, so the setup is not re-run (captures /NOGUI lore).
    HarvestInstallerArgs {
        args: String,
    },
    /// Run an exe through the resolved runtime (patch installers etc.).
    Wineexec {
        exe: PathBuf,
        args: String,
    },
    /// `task: winetricks` — bridged to a user-installed winetricks binary.
    Winetricks {
        verbs: Vec<String>,
    },
    /// `files:` download (id, url).
    Download {
        id: String,
        url: String,
    },
    /// `extract: {file: id-or-path, dst}`.
    Extract {
        file: PathBuf,
        dst: PathBuf,
    },
    /// `merge`/`copy`: src file/dir → dst (src may be a downloaded file id).
    Merge {
        src: PathBuf,
        dst: PathBuf,
    },
    Move {
        src: PathBuf,
        dst: PathBuf,
    },
    WriteFile {
        file: PathBuf,
        data: String,
    },
    /// `write_config`: INI `[section] key=value` merge.
    WriteConfig {
        file: PathBuf,
        section: String,
        values: BTreeMap<String, String>,
    },
    Chmodx {
        file: PathBuf,
    },
    Mkdir {
        dirs: Vec<PathBuf>,
    },
    Registry {
        key: String,
        values: BTreeMap<String, String>,
    },
    Launch {
        exe: Option<String>,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
}

/// A step that will not run, with the reason (rendered to the user).
#[derive(Debug, Clone)]
pub struct Skipped {
    pub index: usize,
    pub verb: String,
    pub reason: String,
}

/// The planned recipe: applied steps (in order) + skipped steps.
#[derive(Debug, Default)]
pub struct RecipePlan {
    pub steps: Vec<(usize, Step)>,
    pub skipped: Vec<Skipped>,
    pub installer_args: Vec<String>,
    pub launch_exe: Option<String>,
    pub launch_args: Vec<String>,
    pub launch_env: BTreeMap<String, String>,
}

impl RecipePlan {
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
            && self.skipped.is_empty()
            && self.installer_args.is_empty()
            && self.launch_exe.is_none()
            && self.launch_args.is_empty()
            && self.launch_env.is_empty()
    }
}

/// Paths + values the executor and substitution need.
#[derive(Debug, Clone)]
pub struct RecipeCtx {
    pub wine: PathBuf,
    pub prefix: PathBuf,
    pub install_dir: PathBuf,
    pub bundle: PathBuf,
    pub cache: PathBuf,
    pub user: String,
    pub width: u32,
    pub height: u32,
    /// `script.variables` custom substitutions.
    pub vars: BTreeMap<String, String>,
}

impl RecipeCtx {
    /// Substitute Lutris variables (design 11 §3.2). Unknown-variable steps
    /// are the caller's problem: unresolvable strings stay verbatim and the
    /// scope check fails them later.
    pub fn substitute(&self, s: &str) -> String {
        let resolution = format!("{}x{}", self.width, self.height);
        let mut out = s.to_string();
        let pairs: [(&str, String); 9] = [
            ("$GAMEDIR", self.install_dir.to_string_lossy().into_owned()),
            ("$CACHE", self.cache.to_string_lossy().into_owned()),
            ("$PREFIX", self.prefix.to_string_lossy().into_owned()),
            ("$BUNDLE", self.bundle.to_string_lossy().into_owned()),
            ("$USER", self.user.clone()),
            ("$RESOLUTION_WIDTH", self.width.to_string()),
            ("$RESOLUTION_HEIGHT", self.height.to_string()),
            ("$RESOLUTION", resolution),
            ("$WINEBIN", self.wine.to_string_lossy().into_owned()),
        ];
        for (k, v) in &pairs {
            out = out.replace(k, v);
        }
        for (k, v) in &self.vars {
            out = out.replace(&format!("${k}"), v);
        }
        out
    }

    /// Canonicalise and require the path to stay inside the bundle **or the
    /// per-run recipe cache**. `$CACHE` is a first-class working root that
    /// deliberately lives outside the bundle (design 11 §4: `files:` download
    /// → `extract` next to the source → `merge` into the game dir) — the
    /// bundle-only check broke exactly that flow (live finding 2026-10-19:
    /// `pharaoh-cd-cnc-ddraw` aborting the conversion after a successful
    /// install, leaving a launcher-less half-bundle macOS calls "damaged").
    pub fn scope(&self, p: &Path) -> Result<PathBuf, String> {
        let canon = p
            .canonicalize()
            .map_err(|e| format!("cannot resolve {}: {e}", p.display()))?;
        let bundle = self
            .bundle
            .canonicalize()
            .map_err(|e| format!("cannot resolve bundle: {e}"))?;
        if canon.starts_with(&bundle) {
            return Ok(canon);
        }
        if let Ok(cache) = self.cache.canonicalize()
            && canon.starts_with(&cache)
        {
            return Ok(canon);
        }
        Err(format!(
            "path escapes the bundle and recipe cache: {} (bundle: {})",
            canon.display(),
            bundle.display()
        ))
    }
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// Single-key-map helper: `files:`/`installer:` entries are `{key: payload}`.
fn single_key(step: &Value) -> Option<(String, &Value)> {
    step.as_object()
        .and_then(|o| o.iter().next().map(|(k, v)| (k.to_string(), v)))
}

/// File ids from `script.files` → URL (or `N/A:` user-prompt marker).
pub fn parse_files(script: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(list) = script.get("files").and_then(Value::as_array) {
        for entry in list {
            if let Some((id, v)) = single_key(entry) {
                out.push((id, s(v)));
            }
        }
    }
    out
}

/// Classify the script into a [`RecipePlan`] (nothing runs yet).
pub fn plan(script: &Value, ctx: &RecipeCtx) -> RecipePlan {
    let mut plan = RecipePlan::default();
    let empty = Vec::new();
    let steps = script
        .get("installer")
        .and_then(Value::as_array)
        .unwrap_or(&empty);

    for (idx, raw) in steps.iter().enumerate() {
        let verb = single_key(raw)
            .map(|(k, _)| k)
            .unwrap_or_else(|| "?".into());
        match single_key(raw) {
            Some((k, body)) if k == "task" => {
                let name = body.get("name").and_then(Value::as_str).unwrap_or("");
                match name {
                    "wineexec" => {
                        // CD-based scripts exec from $DISC — the offline flow
                        // has no disc; skip loudly.
                        if body
                            .get("executable")
                            .map(|e| s(e).contains("$DISC"))
                            .unwrap_or(false)
                        {
                            plan.skipped.push(Skipped {
                                index: idx,
                                verb: "task:wineexec".into(),
                                reason: "disc-path executable in the offline flow".into(),
                            });
                            continue;
                        }
                        let args = body
                            .get("args")
                            .map(|a| ctx.substitute(&s(a)))
                            .unwrap_or_default();
                        let exe_ref = body.get("executable").map(s).unwrap_or_default();
                        // A file-id reference = the script's GOG setup (the
                        // corpus's convention); gogo already installed, so the
                        // setup is not re-run — its flags are harvested.
                        let is_file_id = !exe_ref.contains(['/', '\\', '$'])
                            && parse_files(script).iter().any(|(id, _)| *id == exe_ref);
                        if is_file_id {
                            plan.installer_args
                                .extend(args.split_whitespace().map(str::to_string));
                            plan.steps.push((idx, Step::HarvestInstallerArgs { args }));
                        } else {
                            let exe = ctx.substitute(&exe_ref);
                            plan.steps.push((
                                idx,
                                Step::Wineexec {
                                    exe: PathBuf::from(exe),
                                    args,
                                },
                            ));
                        }
                    }
                    "winetricks" => {
                        let verbs = match body.get("app") {
                            Some(Value::String(v)) => vec![ctx.substitute(v)],
                            Some(Value::Array(a)) => {
                                a.iter().map(|v| ctx.substitute(&s(v))).collect()
                            }
                            _ => vec![],
                        };
                        if verbs.is_empty() {
                            plan.skipped.push(Skipped {
                                index: idx,
                                verb: "winetricks".into(),
                                reason: "no app verbs".into(),
                            });
                        } else {
                            plan.steps.push((idx, Step::Winetricks { verbs }));
                        }
                    }
                    _ => plan.skipped.push(Skipped {
                        index: idx,
                        verb: format!("task:{name}"),
                        reason: "unsupported task".into(),
                    }),
                }
            }
            Some((k, body)) if k == "extract" => {
                let dst = body
                    .get("dst")
                    .map(|d| ctx.substitute(&s(d)))
                    .unwrap_or_default();
                let file = body.get("file").map(s).unwrap_or_default();
                plan.steps.push((
                    idx,
                    Step::Extract {
                        file: PathBuf::from(ctx.substitute(&resolve_file(script, &file, ctx))),
                        dst: PathBuf::from(dst),
                    },
                ));
            }
            Some((k, body)) if k == "merge" || k == "copy" => {
                let (src, dst) = two_paths(script, body, ctx);
                plan.steps.push((idx, Step::Merge { src, dst }));
            }
            Some((k, body)) if k == "move" => {
                let (src, dst) = two_paths(script, body, ctx);
                plan.steps.push((idx, Step::Move { src, dst }));
            }
            Some((k, body)) if k == "write_file" => {
                let file =
                    PathBuf::from(ctx.substitute(&body.get("file").map(s).unwrap_or_default()));
                let data = body
                    .get("data")
                    .map(|d| ctx.substitute(&s(d)))
                    .unwrap_or_default();
                plan.steps.push((idx, Step::WriteFile { file, data }));
            }
            Some((k, body)) if k == "write_config" => {
                let file =
                    PathBuf::from(ctx.substitute(&body.get("file").map(s).unwrap_or_default()));
                let section = body
                    .get("data")
                    .and_then(|d| d.as_object())
                    .and_then(|o| o.iter().next())
                    .map(|(sec, vals)| (sec.clone(), vals.clone()));
                match section {
                    Some((sec, vals)) => {
                        let mut map = BTreeMap::new();
                        let skipped_before = plan.skipped.len();
                        if let Some(o) = vals.as_object() {
                            for (kk, vv) in o {
                                // Lutris writes `str(value)`: Python spells
                                // the booleans `True` and `False`.
                                let text = match vv {
                                    Value::String(text) => text.clone(),
                                    Value::Bool(true) => "True".into(),
                                    Value::Bool(false) => "False".into(),
                                    Value::Number(number) => number.to_string(),
                                    Value::Null | Value::Array(_) | Value::Object(_) => {
                                        plan.skipped.push(Skipped {
                                            index: idx,
                                            verb: "write_config".into(),
                                            reason: format!(
                                                "`{sec}.{kk}` is not text, a number or a boolean"
                                            ),
                                        });
                                        continue;
                                    }
                                };
                                map.insert(kk.clone(), text);
                            }
                        }
                        // Every value skipped: no step, so no empty file.
                        if !map.is_empty() || plan.skipped.len() == skipped_before {
                            plan.steps.push((
                                idx,
                                Step::WriteConfig {
                                    file,
                                    section: sec,
                                    values: map,
                                },
                            ));
                        }
                    }
                    None => plan.skipped.push(Skipped {
                        index: idx,
                        verb: "write_config".into(),
                        reason: "no data".into(),
                    }),
                }
            }
            Some((k, body)) if k == "chmodx" => {
                let file = PathBuf::from(ctx.substitute(&s(body)));
                plan.steps.push((idx, Step::Chmodx { file }));
            }
            Some((k, _)) if k == "insert_disc" || k == "insert-disc" || k == "execute" => {
                let reason = if k == "execute" {
                    "runs host shell commands, which gogo never does".into()
                } else {
                    "offline installer flow has no disc".into()
                };
                plan.skipped.push(Skipped {
                    index: idx,
                    verb: k,
                    reason,
                });
            }
            _ => plan.skipped.push(Skipped {
                index: idx,
                verb,
                reason: "unknown step".into(),
            }),
        }
    }

    // `game:` → entry point + args; `system:` → env; `wine.overrides` → registry.
    if let Some(game) = script.get("game") {
        if let Some(exe) = game.get("exe").and_then(Value::as_str) {
            plan.launch_exe = Some(ctx.substitute(exe));
        }
        if let Some(args) = game.get("args") {
            match args {
                Value::String(a) => plan
                    .launch_args
                    .extend(a.split_whitespace().map(str::to_string)),
                Value::Array(a) => plan
                    .launch_args
                    .extend(a.iter().map(|v| ctx.substitute(&s(v)))),
                _ => {}
            }
        }
    }
    if let Some(env) = script
        .get("system")
        .and_then(|s| s.get("env"))
        .and_then(Value::as_object)
    {
        for (k, v) in env {
            plan.launch_env.insert(k.clone(), ctx.substitute(&s(v)));
        }
    }
    if let Some(over) = script
        .get("wine")
        .and_then(|w| w.get("overrides"))
        .and_then(Value::as_object)
    {
        // DllOverrides registry writes are applied as registry steps (order:
        // before user steps — they are prefix config).
        let key = "HKEY_CURRENT_USER\\Software\\Wine\\DllOverrides".to_string();
        let values: BTreeMap<String, String> =
            over.iter().map(|(k, v)| (k.clone(), s(v))).collect();
        if !values.is_empty() {
            plan.steps
                .insert(0, (usize::MAX, Step::Registry { key, values }));
        }
    }
    plan
}

/// `extract`/`merge` file references may be a `files:` id or a path.
fn resolve_file(script: &Value, id_or_path: &str, ctx: &RecipeCtx) -> String {
    if let Some((_, url)) = parse_files(script)
        .into_iter()
        .find(|(id, _)| id == id_or_path)
    {
        // caller downloads into cache under the id
        let _ = url;
        return ctx.cache.join(id_or_path).to_string_lossy().into_owned();
    }
    ctx.substitute(id_or_path)
}

fn two_paths(script: &Value, body: &Value, ctx: &RecipeCtx) -> (PathBuf, PathBuf) {
    let get = |k: &str| -> String {
        body.get(k)
            .map(s)
            .map(|v| resolve_file(script, &v, ctx))
            .unwrap_or_default()
    };
    (PathBuf::from(get("src")), PathBuf::from(get("dst")))
}

/// Execute applied steps in order. `emit` reports each step; failures abort
/// with `MacAppError::Recipe` (design 11 §6). `files:` downloads are handled
/// by the caller (they precede steps and feed `resolve_file`).
pub struct Executor<'a> {
    pub ctx: &'a RecipeCtx,
    /// Registry/wineexec/winetricks callbacks live on the pipeline side (they
    /// need the runtime); the executor asks via these hooks.
    pub run_wine: &'a mut dyn FnMut(&[String]) -> Result<(), MacAppError>,
    pub run_winetricks: &'a mut dyn FnMut(&[String]) -> Result<bool, MacAppError>,
}

impl Executor<'_> {
    pub fn run(&mut self, plan: &RecipePlan) -> Result<(), MacAppError> {
        for (_idx, step) in &plan.steps {
            match step {
                Step::HarvestInstallerArgs { .. } => {} // applied by the caller pre-install
                Step::Wineexec { exe, args } => {
                    let exe = self
                        .ctx
                        .scope(exe)
                        .map_err(|e| MacAppError::Recipe(format!("wineexec: {e}")))?;
                    let mut argv = vec![exe.to_string_lossy().into_owned()];
                    argv.extend(args.split_whitespace().map(str::to_string));
                    (self.run_wine)(&argv)?;
                }
                Step::Winetricks { verbs } => {
                    // The hook locates the user's winetricks and runs the
                    // verbs; absence is a handled skip (hook emits the
                    // RecipeSkipped with the verb list — design 11 §3.1).
                    (self.run_winetricks)(verbs)?;
                }
                Step::Registry { key, values } => {
                    for (name, value) in values {
                        let argv = vec![
                            "reg.exe".to_string(),
                            "add".to_string(),
                            key.clone(),
                            "/v".to_string(),
                            name.clone(),
                            "/t".to_string(),
                            "REG_SZ".to_string(),
                            "/d".to_string(),
                            value.clone(),
                            "/f".to_string(),
                        ];
                        (self.run_wine)(&argv)?;
                    }
                }
                Step::Extract { file, dst } => {
                    let dst = self
                        .ctx
                        .scope(dst)
                        .map_err(|e| MacAppError::Recipe(format!("extract: {e}")))?;
                    let file = self
                        .ctx
                        .scope(file)
                        .map_err(|e| MacAppError::Recipe(format!("extract: {e}")))?;
                    extract_archive(&file, &dst)?;
                }
                Step::Merge { src, dst } | Step::Move { src, dst } => {
                    let is_move = matches!(step, Step::Move { .. });
                    let src = self.ctx.scope(src).map_err(|e| {
                        MacAppError::Recipe(format!(
                            "{verb}: {e}",
                            verb = if is_move { "move" } else { "merge" }
                        ))
                    })?;
                    let dst = self.ctx.scope(dst).map_err(|e| {
                        MacAppError::Recipe(format!(
                            "{verb}: {e}",
                            verb = if is_move { "move" } else { "merge" }
                        ))
                    })?;
                    if src.is_dir() {
                        copy_dir(&src, &dst)?;
                        if is_move {
                            crate::gog::materialize::remove_tree(&src).ok();
                        }
                    } else {
                        if let Some(parent) = dst.parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        std::fs::copy(&src, &dst)?;
                        if is_move {
                            std::fs::remove_file(&src).ok();
                        }
                    }
                }
                Step::WriteFile { file, data } => {
                    let file = self
                        .ctx
                        .scope(file)
                        .map_err(|e| MacAppError::Recipe(format!("write_file: {e}")))?;
                    if let Some(parent) = file.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(file, data)?;
                }
                Step::WriteConfig {
                    file,
                    section,
                    values,
                } => {
                    let file = self
                        .ctx
                        .scope(file)
                        .map_err(|e| MacAppError::Recipe(format!("write_config: {e}")))?;
                    if let Some(parent) = file.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    write_ini(&file, section, values)?;
                }
                Step::Chmodx { file } => {
                    #[cfg(unix)]
                    {
                        let file = self
                            .ctx
                            .scope(file)
                            .map_err(|e| MacAppError::Recipe(format!("chmodx: {e}")))?;
                        use std::os::unix::fs::PermissionsExt;
                        let mut perm = std::fs::metadata(&file)?.permissions();
                        perm.set_mode(perm.mode() | 0o755);
                        std::fs::set_permissions(&file, perm)?;
                    }
                    #[cfg(not(unix))]
                    let _ = file;
                }
                Step::Mkdir { dirs } => {
                    for d in dirs {
                        let d = self
                            .ctx
                            .scope(d)
                            .map_err(|e| MacAppError::Recipe(format!("mkdir: {e}")))?;
                        std::fs::create_dir_all(d)?;
                    }
                }
                Step::Launch { .. } => {} // applied by the caller via launch.conf
                Step::Download { .. } => {} // applied by the caller before steps
            }
        }
        Ok(())
    }
}

/// zip / tar / tar.gz / tar.xz / 7z (via the shim readers, design 12 D5); rar
pub fn extract_archive(archive: &Path, dst: &Path) -> Result<(), MacAppError> {
    std::fs::create_dir_all(dst)?;
    let name = archive.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let err = |what: &str, e: String| MacAppError::Recipe(format!("extract {what}: {e}"));
    // Recipe-cache downloads are stored under their bare `files:` id
    // (`$CACHE/update`), so the filename carries no extension — sniff the
    // container by magic bytes first, keep the extension as fallback
    // (live finding 2026-10-19: pharaoh-cd-cnc-ddraw patch chain).
    let kind = match sniff_kind(archive) {
        Some(k) => k,
        None => ext_kind(name),
    };
    match kind {
        ArchiveKind::Zip => {
            let file = std::fs::File::open(archive).map_err(|e| err("zip", e.to_string()))?;
            let mut zip = zip::ZipArchive::new(file).map_err(|e| err("zip", e.to_string()))?;
            for i in 0..zip.len() {
                let mut entry = zip.by_index(i).map_err(|e| err("zip", e.to_string()))?;
                let Some(rel) = entry.enclosed_name() else {
                    return Err(err("zip", "unsafe entry path".into()));
                };
                let out = dst.join(rel);
                if entry.is_dir() {
                    std::fs::create_dir_all(&out)?;
                } else {
                    if let Some(parent) = out.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let mut out_file = std::fs::File::create(&out)?;
                    std::io::copy(&mut entry, &mut out_file)?;
                }
            }
            Ok(())
        }
        ArchiveKind::TarGz => extract_tar(archive, dst, Some(flate2::read::GzDecoder::new)),
        ArchiveKind::TarXz => extract_tar(archive, dst, Some(xz2::read::XzDecoder::new)),
        ArchiveKind::Tar => extract_tar(archive, dst, None::<fn(std::fs::File) -> std::fs::File>),
        ArchiveKind::SevenZ => {
            gogo_shims::extract_7z(archive, dst, &[]).map_err(|e| err("7z", e))?;
            Ok(())
        }
        ArchiveKind::Unknown => Err(MacAppError::Recipe(format!(
            "extract: unsupported archive format '{name}' (zip/tar/7z; rar stays v2)"
        ))),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArchiveKind {
    Zip,
    TarGz,
    TarXz,
    Tar,
    SevenZ,
    Unknown,
}

fn ext_kind(name: &str) -> ArchiveKind {
    let lower = name.to_lowercase();
    if lower.ends_with(".zip") {
        ArchiveKind::Zip
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        ArchiveKind::TarGz
    } else if lower.ends_with(".tar.xz") {
        ArchiveKind::TarXz
    } else if lower.ends_with(".tar") {
        ArchiveKind::Tar
    } else if lower.ends_with(".7z") {
        ArchiveKind::SevenZ
    } else {
        ArchiveKind::Unknown
    }
}

/// Container detection by leading magic bytes (and `ustar` at offset 257 for
/// plain tar). Returns `None` when the bytes match nothing known — the caller
/// falls back to the filename extension.
fn sniff_kind(archive: &Path) -> Option<ArchiveKind> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(archive).ok()?;
    let mut head = [0u8; 262];
    let n = f.read(&mut head).ok()?;
    let h = &head[..n];
    if h.starts_with(b"PK\x03\x04") || h.starts_with(b"PK\x05\x06") {
        return Some(ArchiveKind::Zip);
    }
    if h.starts_with(b"7z\xBC\xAF\x27\x1C") {
        return Some(ArchiveKind::SevenZ);
    }
    if h.starts_with(b"\x1F\x8B") {
        return Some(ArchiveKind::TarGz);
    }
    if h.starts_with(b"\xFD7zXZ\x00") {
        return Some(ArchiveKind::TarXz);
    }
    if h.len() >= 262 && &h[257..262] == b"ustar" {
        return Some(ArchiveKind::Tar);
    }
    None
}

fn extract_tar<R: std::io::Read + 'static>(
    archive: &Path,
    dst: &Path,
    decode: Option<impl Fn(std::fs::File) -> R>,
) -> Result<(), MacAppError> {
    use std::io::Read as _;
    let file = std::fs::File::open(archive)?;
    let mut reader: Box<dyn std::io::Read> = match decode {
        Some(f) => Box::new(f(file)),
        None => Box::new(file),
    };
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf)?;
    let mut tar = tar::Archive::new(&buf[..]);
    tar.unpack(dst)
        .map_err(|e| MacAppError::Recipe(format!("extract tar: {e}")))
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else if !ty.is_symlink() {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Minimal INI merge: rewrite the keys of `[section]` in place and add the
/// missing ones after the last key line of its first occurrence, appending
/// the section when the file has none. An empty `section` is the unnamed part
/// before the first header (the whole file when it has no headers).
fn write_ini(
    file: &Path,
    section: &str,
    values: &BTreeMap<String, String>,
) -> Result<(), MacAppError> {
    // Only a missing file is empty: writing after any other read error (not
    // UTF-8, say) would replace the file with just the merged keys.
    let content = match std::fs::read_to_string(file) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(MacAppError::Recipe(format!(
                "write_config: cannot read {}: {e}",
                file.display()
            )));
        }
    };
    // A byte order mark would hide a header on the first line: set it aside.
    let (bom, content) = match content.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", content.as_str()),
    };
    // Every line keeps its own ending; added lines take the first line's.
    let mut lines: Vec<String> = content.split_inclusive('\n').map(str::to_string).collect();
    let eol = if lines.first().is_some_and(|l| l.ends_with("\r\n")) {
        "\r\n"
    } else {
        "\n"
    };
    let insert = |lines: &mut Vec<String>, at: usize, text: String| {
        if let Some(before) = lines[..at].last_mut()
            && !before.ends_with('\n')
        {
            before.push_str(eol);
        }
        lines.insert(at, text + eol);
    };
    // `[name]`, optionally followed by a comment.
    let is_target = |line: &str| {
        !section.is_empty()
            && line
                .trim()
                .strip_prefix('[')
                .and_then(|rest| rest.split_once(']'))
                .is_some_and(|(name, rest)| {
                    let rest = rest.trim_start();
                    name.eq_ignore_ascii_case(section)
                        && (rest.is_empty() || rest.starts_with([';', '#']))
                })
    };
    for (k, v) in values {
        let mut replaced = false;
        let mut in_section = section.is_empty();
        let mut in_first = true;
        let mut insert_at = None;
        for (i, line) in lines.iter_mut().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with('[') {
                in_first &= !in_section;
                in_section = is_target(trimmed);
                if in_section && in_first {
                    insert_at = Some(i + 1);
                }
                continue;
            }
            if !in_section {
                continue;
            }
            if in_first && !trimmed.starts_with([';', '#']) && trimmed.contains('=') {
                insert_at = Some(i + 1);
            }
            if trimmed
                .split_once('=')
                .is_some_and(|(name, _)| name.trim_end().eq_ignore_ascii_case(k))
            {
                let ending = &line[line.trim_end_matches(['\r', '\n']).len()..];
                *line = format!("{k}={v}{ending}");
                replaced = true;
            }
        }
        if !replaced {
            let at = insert_at.unwrap_or_else(|| {
                if !section.is_empty() {
                    let end = lines.len();
                    insert(&mut lines, end, format!("[{section}]"));
                    lines.len()
                } else if lines.iter().any(|l| l.trim_start().starts_with('[')) {
                    0
                } else {
                    lines.len()
                }
            });
            insert(&mut lines, at, format!("{k}={v}"));
        }
    }
    std::fs::write(file, bom.to_string() + &lines.concat())?;
    Ok(())
}

/// Wine invocation with the staged prefix (timeout + null stdio, 10 §2).
pub fn wine_command(wine: &Path, prefix: &Path, argv: &[String]) -> Command {
    let mut cmd = super::runtime::wine_cmd(wine, wine);
    cmd.args(argv)
        .env("WINEPREFIX", prefix)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd
}

/// Run a wine argv inside the prefix with the usual timeout guard.
pub fn run_in_prefix(
    wine: &Path,
    prefix: &Path,
    argv: &[String],
    timeout: Duration,
) -> Result<(), MacAppError> {
    let mut cmd = wine_command(wine, prefix, argv);
    let status = run_with_timeout(&mut cmd, timeout);
    match status {
        Some(s) if s.success() => Ok(()),
        Some(s) => Err(MacAppError::Recipe(format!(
            "step failed: {} exited {s}",
            argv.first().map(String::as_str).unwrap_or("wine")
        ))),
        None => Err(MacAppError::Recipe(format!(
            "step failed: {} timed out",
            argv.first().map(String::as_str).unwrap_or("wine")
        ))),
    }
}

/// `C:\GOG\game\X.exe` → `<prefix>/drive_c/GOG/game/X.exe`.
pub fn windows_to_posix(prefix: &Path, win: &str) -> PathBuf {
    let trimmed = win.trim_start_matches("\\\\?\\");
    let mut parts = trimmed.split(['\\', '/']);
    let drive = parts.next().unwrap_or("C:");
    let letter = drive.chars().next().unwrap_or('c').to_ascii_lowercase();
    let mut out = prefix.join(format!("drive_{letter}"));
    for seg in parts {
        if !seg.is_empty() {
            out.push(seg);
        }
    }
    out
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::fs::File;

    fn fixture(name: &str) -> Value {
        // fixtures are the raw API response; the script is results[0]
        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(format!("tests/fixtures/{name}")).unwrap(),
        )
        .unwrap();
        v["results"][0]["script"].clone()
    }

    fn ctx(tmp: &Path) -> RecipeCtx {
        for d in ["Resources/prefix/drive_c/GOG/game", "Resources", "cache"] {
            std::fs::create_dir_all(tmp.join("B.app").join(d)).unwrap();
        }
        RecipeCtx {
            wine: tmp.join("B.app/Resources/wine/bin/wine"),
            prefix: tmp.join("B.app/Resources/prefix"),
            install_dir: tmp.join("B.app/Resources/prefix/drive_c/GOG/game"),
            bundle: tmp.join("B.app"),
            cache: tmp.join("B.app/cache"),
            user: "tester".into(),
            width: 1920,
            height: 1080,
            vars: BTreeMap::new(),
        }
    }

    #[test]
    fn cuphead_harvests_nogui_flags_and_plans_winetricks() {
        let script = fixture("lutris-cuphead-gog.json");
        let tmp = tempfile::tempdir().unwrap();
        let c = ctx(tmp.path());
        let plan = plan(&script, &c);
        assert!(
            plan.installer_args.iter().any(|a| a == "/NOGUI"),
            "installer args must harvest /NOGUI: {:?}",
            plan.installer_args
        );
        assert!(
            plan.steps.iter().any(
                |(_, s)| matches!(s, Step::Winetricks { verbs } if verbs == &vec!["corefonts"])
            )
        );
        // cuphead-gog has no wine.overrides — nothing to registry-apply
        assert!(
            !plan
                .steps
                .iter()
                .any(|(_, s)| matches!(s, Step::Registry { .. }))
        );
    }

    #[test]
    fn pharaoh_script_classifies_extract_merge_and_config() {
        let script = fixture("lutris-pharaoh-cd-cnc-ddraw.json");
        let tmp = tempfile::tempdir().unwrap();
        let c = ctx(tmp.path());
        let plan = plan(&script, &c);
        assert!(
            plan.steps
                .iter()
                .any(|(_, s)| matches!(s, Step::Extract { .. }))
        );
        assert!(
            plan.steps
                .iter()
                .any(|(_, s)| matches!(s, Step::Merge { .. }))
        );
        assert!(
            plan.steps
                .iter()
                .any(|(_, s)| matches!(s, Step::WriteConfig { section, .. } if section == "ddraw"))
        );
        // launch exe override from game:
        assert!(plan.launch_exe.is_some());
    }

    #[test]
    fn scope_rejects_escapes_but_allows_the_recipe_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let c = ctx(tmp.path());
        let outside = tmp.path().join("outside.txt");
        std::fs::write(&outside, b"x").unwrap();
        assert!(c.scope(&outside).is_err());
        let inside = c.bundle.join("Resources/prefix/drive_c/GOG/game/f.txt");
        std::fs::write(&inside, b"x").unwrap();
        assert!(c.scope(&inside).is_ok());
        // $CACHE is a legal working root outside the bundle (design 11 §4):
        // extract-then-merge flows target it.
        std::fs::create_dir_all(&c.cache).unwrap();
        let cached = c.cache.join("cnc-ddraw.zip");
        std::fs::write(&cached, b"x").unwrap();
        assert!(c.scope(&cached).is_ok());
        assert!(c.scope(&c.cache).is_ok());
    }

    #[test]
    fn extract_archive_unpacks_a_zip_by_content() {
        use std::io::Write as _;
        // (case, source name, directory entry, file entry, file data)
        type Row<'a> = (&'a str, &'a str, Option<&'a str>, &'a str, &'a [u8]);
        let rows: [Row; 2] = [
            // files: ids land in the cache with no extension (live finding
            // 2026-10-19): the container must be detected by magic bytes.
            (
                "extensionless cache download",
                "update", // bare files: id, no .zip
                None,
                "enhancepack.exe",
                b"MZ",
            ),
            (
                ".zip with a dir entry",
                "t.zip",
                Some("sub/"),
                "sub/a.txt",
                b"hello",
            ),
        ];
        for (case, name, dir_entry, entry, data) in rows {
            let tmp = tempfile::tempdir().unwrap();
            let c = ctx(tmp.path());
            std::fs::create_dir_all(&c.cache).unwrap();
            // build a zip with zip crate itself (dev parity with runtime use)
            let src_zip = c.cache.join(name);
            let file = File::create(&src_zip).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            if let Some(dir) = dir_entry {
                zip.add_directory(dir, zip::write::SimpleFileOptions::default())
                    .unwrap();
            }
            zip.start_file(entry, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data).unwrap();
            zip.finish().unwrap();
            let dst = c.cache.join("out");
            extract_archive(&src_zip, &dst).unwrap();
            assert_eq!(std::fs::read(dst.join(entry)).unwrap(), data, "{case}");
        }
    }

    #[test]
    fn unsupported_and_shell_steps_are_skipped_loud() {
        let script: Value = serde_json::json!({
            "installer": [
                {"execute": {"command": "rm -rf /"}},
                {"insert_disc": {"description": "insert cd"}},
                {"task": {"name": "create_prefix", "prefix": "$GAMEDIR"}},
                {"mystery_step": {}}
            ]
        });
        let tmp = tempfile::tempdir().unwrap();
        let c = ctx(tmp.path());
        let plan = plan(&script, &c);
        assert_eq!(plan.steps.len(), 0);
        let reasons: Vec<&str> = plan.skipped.iter().map(|s| s.verb.as_str()).collect();
        assert!(reasons.contains(&"execute"));
        assert!(reasons.contains(&"insert_disc"));
        assert!(reasons.contains(&"task:create_prefix"));
        assert!(reasons.contains(&"mystery_step"));
    }

    #[test]
    fn executor_runs_file_ops_and_reports_registry_argv() {
        let tmp = tempfile::tempdir().unwrap();
        let c = ctx(tmp.path());
        // src file inside bundle; dst next to it
        let src = c.cache.join("patched.exe");
        std::fs::create_dir_all(&c.cache).unwrap();
        std::fs::write(&src, b"new-exe").unwrap();
        let game_file = c.install_dir.join("Game.exe");
        std::fs::write(&game_file, b"old-exe").unwrap();
        let plan = RecipePlan {
            steps: vec![
                (
                    0,
                    Step::Merge {
                        src: src.clone(),
                        dst: game_file.clone(),
                    },
                ),
                (
                    1,
                    Step::Registry {
                        key: "HKCU\\Software\\T".into(),
                        values: BTreeMap::from([("A".to_string(), "1".to_string())]),
                    },
                ),
            ],
            ..Default::default()
        };
        let mut reg_argv_log: Vec<Vec<String>> = Vec::new();
        let mut run_wine = |argv: &[String]| -> Result<(), MacAppError> {
            reg_argv_log.push(argv.to_vec());
            Ok(())
        };
        let mut run_winetricks = |_: &[String]| -> Result<bool, MacAppError> { Ok(true) };
        Executor {
            ctx: &c,
            run_wine: &mut run_wine,
            run_winetricks: &mut run_winetricks,
        }
        .run(&plan)
        .unwrap();
        assert_eq!(std::fs::read(&game_file).unwrap(), b"new-exe");
        let want: Vec<String> = [
            "reg.exe",
            "add",
            "HKCU\\Software\\T",
            "/v",
            "A",
            "/t",
            "REG_SZ",
            "/d",
            "1",
            "/f",
        ]
        .map(String::from)
        .into();
        assert_eq!(reg_argv_log, [want]);
    }
}

// Not in `tests`: that module is macOS-only and `write_ini` is portable.
#[cfg(test)]
mod ini_tests {
    use super::*;

    fn write(file: &Path, section: &str, pairs: &[(&str, &str)]) {
        let values = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        write_ini(file, section, &values).unwrap();
    }

    fn merge(before: &str, section: &str, pairs: &[(&str, &str)]) -> String {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("game.ini");
        std::fs::write(&file, before).unwrap();
        write(&file, section, pairs);
        std::fs::read_to_string(&file).unwrap()
    }

    #[test]
    fn missing_key_stays_in_a_section_that_is_not_last() {
        assert_eq!(
            merge(
                "[ddraw]\nrenderer=opengl\nwidth=640\n\n; next\n[other]\nk=v\n",
                "ddraw",
                &[("renderer", "gdi"), ("windowed", "true")],
            ),
            "[ddraw]\nrenderer=gdi\nwidth=640\nwindowed=true\n\n; next\n[other]\nk=v\n"
        );
    }

    #[test]
    fn missing_key_goes_under_the_header_of_an_empty_section() {
        assert_eq!(
            merge(
                "[ddraw]\n; none yet\n\n[other]\nk=v\n",
                "ddraw",
                &[("windowed", "true")],
            ),
            "[ddraw]\nwindowed=true\n; none yet\n\n[other]\nk=v\n"
        );
    }

    #[test]
    fn missing_section_is_appended_with_its_keys() {
        assert_eq!(
            merge("[other]\nk=v\n", "ddraw", &[("a", "1"), ("b", "2")]),
            "[other]\nk=v\n[ddraw]\na=1\nb=2\n"
        );
    }

    #[test]
    fn unnamed_section_ends_at_the_first_header() {
        assert_eq!(
            merge("a=1\n\n[other]\nb=2\n", "", &[("a", "9"), ("b", "3")],),
            "a=9\nb=3\n\n[other]\nb=2\n"
        );
    }

    #[test]
    fn unnamed_section_without_keys_starts_the_file() {
        assert_eq!(
            merge("[other]\nk=v\n", "", &[("a", "1"), ("b", "2")]),
            "a=1\nb=2\n[other]\nk=v\n"
        );
    }

    #[test]
    fn file_without_headers_is_one_section() {
        assert_eq!(
            merge("a=1\n; end\n", "", &[("a", "9"), ("b", "2")]),
            "a=9\nb=2\n; end\n"
        );
        assert_eq!(merge("; only\n", "", &[("a", "1")]), "; only\na=1\n");
    }

    #[test]
    fn missing_key_goes_into_the_first_of_a_repeated_section() {
        assert_eq!(
            merge(
                "[ddraw]\na=1\n[other]\nk=v\n[ddraw]\nb=2\n",
                "ddraw",
                &[("b", "3"), ("c", "4")],
            ),
            "[ddraw]\na=1\nc=4\n[other]\nk=v\n[ddraw]\nb=3\n"
        );
    }

    #[test]
    fn several_missing_keys_keep_their_order() {
        assert_eq!(
            merge(
                "[ddraw]\nz=0\n[other]\nk=v\n",
                "ddraw",
                &[("a", "1"), ("b", "2"), ("c", "3")],
            ),
            "[ddraw]\nz=0\na=1\nb=2\nc=3\n[other]\nk=v\n"
        );
    }

    #[test]
    fn second_identical_merge_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("game.ini");
        std::fs::write(&file, "[ddraw]\nwidth=640\n[other]\nk=v\n").unwrap();
        let pairs = [("width", "800"), ("windowed", "true")];
        let want = "[ddraw]\nwidth=800\nwindowed=true\n[other]\nk=v\n";
        for _ in 0..2 {
            write(&file, "ddraw", &pairs);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), want);
        }
    }

    #[test]
    fn header_with_trailing_space_or_comment_is_the_section() {
        for header in [
            "[ddraw] ",
            "[ddraw]\t",
            "[ddraw] ; settings",
            "[DDraw]# settings",
        ] {
            assert_eq!(
                merge(&format!("{header}\na=1\n[other]\n"), "ddraw", &[("b", "2")]),
                format!("{header}\na=1\nb=2\n[other]\n"),
                "{header:?}"
            );
        }
        assert_eq!(
            merge("[ddraw] x\n", "ddraw", &[("a", "1")]),
            "[ddraw] x\n[ddraw]\na=1\n"
        );
    }

    #[test]
    fn keys_match_ignoring_case() {
        assert_eq!(
            merge(
                "[ddraw]\nWindowed = false\nwindowed_x=1\n",
                "ddraw",
                &[("windowed", "true")],
            ),
            "[ddraw]\nwindowed=true\nwindowed_x=1\n"
        );
    }

    #[test]
    fn mixed_endings_and_a_missing_final_newline_are_kept() {
        assert_eq!(
            merge("[ddraw]\r\na=1\nb=2", "ddraw", &[("a", "9")]),
            "[ddraw]\r\na=9\nb=2"
        );
        assert_eq!(
            merge("[ddraw]\r\na=1", "ddraw", &[("b", "2")]),
            "[ddraw]\r\na=1\r\nb=2\r\n"
        );
        assert_eq!(
            merge("[other]", "ddraw", &[("a", "1")]),
            "[other]\n[ddraw]\na=1\n"
        );
    }

    #[test]
    fn byte_order_mark_stays_first() {
        assert_eq!(
            merge("\u{feff}[ddraw]\na=1\n[other]\n", "ddraw", &[("b", "2")]),
            "\u{feff}[ddraw]\na=1\nb=2\n[other]\n"
        );
        assert_eq!(
            merge("\u{feff}[other]\nk=v\n", "", &[("a", "1")]),
            "\u{feff}a=1\n[other]\nk=v\n"
        );
        assert_eq!(merge("\u{feff}a=1\n", "", &[("a", "2")]), "\u{feff}a=2\n");
    }

    fn planned(script: &Value) -> RecipePlan {
        let ctx = RecipeCtx {
            wine: "/b/wine".into(),
            prefix: "/b/prefix".into(),
            install_dir: "/b/game".into(),
            bundle: "/b".into(),
            cache: "/b/cache".into(),
            user: "tester".into(),
            width: 1920,
            height: 1080,
            vars: BTreeMap::new(),
        };
        plan(script, &ctx)
    }

    fn planned_config(script: &Value) -> (RecipePlan, String, BTreeMap<String, String>) {
        let plan = planned(script);
        let (section, values) = plan
            .steps
            .iter()
            .find_map(|(_, step)| match step {
                Step::WriteConfig {
                    section, values, ..
                } => Some((section.clone(), values.clone())),
                _ => None,
            })
            .expect("a write_config step");
        (plan, section, values)
    }

    #[test]
    fn recipe_booleans_are_written_as_lutris_writes_them() {
        let raw: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/lutris-pharaoh-cd-cnc-ddraw.json"
        ))
        .unwrap();
        let (_, section, values) = planned_config(&raw["results"][0]["script"]);
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("ddraw.ini");
        std::fs::write(&file, "[ddraw]\nwindowed=false\n[other]\n").unwrap();
        write_ini(&file, &section, &values).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "[ddraw]\nwindowed=True\nfullscreen=True\nmaintas=True\n[other]\n"
        );
    }

    #[test]
    fn recipe_values_without_a_text_form_are_skipped_with_a_notice() {
        let script = serde_json::json!({"installer": [{"write_config": {
            "file": "$GAMEDIR/a.ini",
            "data": {"s": {
                "text": "x", "off": false, "int": -3, "float": 1.5,
                "none": null, "list": [1], "map": {"a": 1}
            }}
        }}]});
        let (plan, _, values) = planned_config(&script);
        let values: Vec<(&str, &str)> = values
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            values,
            [
                ("float", "1.5"),
                ("int", "-3"),
                ("off", "False"),
                ("text", "x")
            ]
        );
        let mut reasons: Vec<&str> = plan.skipped.iter().map(|s| s.reason.as_str()).collect();
        reasons.sort_unstable();
        assert_eq!(
            reasons,
            ["list", "map", "none"].map(|k| format!("`s.{k}` is not text, a number or a boolean"))
        );
    }

    #[test]
    fn recipe_step_with_every_value_skipped_is_not_planned() {
        let script = serde_json::json!({"installer": [{"write_config": {
            "file": "$GAMEDIR/a.ini",
            "data": {"s": {"none": null, "list": []}}
        }}]});
        let plan = planned(&script);
        assert!(plan.steps.is_empty(), "{:?}", plan.steps);
        assert_eq!(plan.skipped.len(), 2);
    }

    #[test]
    fn crlf_line_endings_are_kept() {
        assert_eq!(
            merge("[ddraw]\r\na=1\r\n[other]\r\n", "ddraw", &[("b", "2")],),
            "[ddraw]\r\na=1\r\nb=2\r\n[other]\r\n"
        );
    }

    #[test]
    fn unreadable_file_is_left_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("game.ini");
        // Windows-1252, as older games write it.
        let before = b"[ddraw]\nname=Caf\xe9\n";
        std::fs::write(&file, before).unwrap();
        let values = BTreeMap::from([("windowed".to_string(), "true".to_string())]);
        let result = write_ini(&file, "ddraw", &values);
        assert_eq!(std::fs::read(&file).unwrap(), before);
        let error = result.unwrap_err().to_string();
        assert!(error.contains("game.ini"), "{error}");
    }

    #[test]
    fn missing_file_is_created() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("new.ini");
        write(&file, "ddraw", &[("a", "1")]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[ddraw]\na=1\n");
    }
}

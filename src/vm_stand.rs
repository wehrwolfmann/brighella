//! The VM stand (`[stand] vm = "lmde"`): the scenario runs inside a virtual
//! machine of its own — a live session of another distribution — instead of
//! the Xvfb stand of this machine.
//!
//! The host side (this module, driven by the robot):
//!   1. finds the machine's description, `<vms>/<name>/brighella-vm.toml`
//!      ([`VmSpec`]; `<vms>` is `$BRIGHELLA_VM_DIR` or `~/VMs`);
//!   2. takes the machine for itself: an exclusive `flock` on
//!      `<vm>/brighella.lock`, and no other qemu may use the machine's folder,
//!      ISO or disk ([`qemu_uses`]). A busy machine is waited for (`--vm-wait
//!      SECONDS`, looked at once a minute) or the run is skipped honestly; a
//!      qemu of somebody else is never touched;
//!   3. starts qemu with user networking only (no port of the guest is
//!      forwarded to the host), the disk — if any — with `-snapshot` (nothing
//!      is written into it), QMP and the screen on sockets in `<vm>/brighella/`;
//!      the qemu dies with the robot (`PR_SET_PDEATHSIG`);
//!   4. waits for a still graphical screen (QMP `screendump`), opens a terminal
//!      with the keys of the description and types ONE line: it fetches the
//!      guest agent from the robot's channel (an HTTP server on 127.0.0.1, a
//!      free port, seen by the guest as `10.0.2.2`) and starts it detached;
//!   5. through the agent: the description's `setup` (the programs the robot
//!      needs in the guest: `xdotool`, ImageMagick, tesseract), then the
//!      delivery — the robot binary itself, the scenario and the application
//!      (`[stand.deliver] appimage` / `package`) — checked by sha256;
//!   6. runs the robot INSIDE the guest (`--vm-guest`): it attaches to the
//!      guest session's accessibility bus and starts the application there,
//!      so every step — find, press, assert, OCR, colours, screenshots — works
//!      as on the stand; the guest's whole screen is the stand's screen;
//!   7. before the machine goes down (a live session forgets everything) it
//!      brings the guest's output folder, the `collect` files and the user
//!      journal back into the robot's output folder, takes a last QMP
//!      screenshot (`vm-final.png`) and quits its own qemu.
//!
//! Pure decisions (the description, the qemu command line, the busy check,
//! the typed line, the newest delivered file) have tests here.

use crate::util::shell_quote;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The file that describes a machine, in its folder.
pub const SPEC_FILE: &str = "brighella-vm.toml";
/// The robot's own working folder inside the machine's folder (sockets,
/// screenshots of the boot, uploads); emptied at the start of every run.
pub const RUN_DIR: &str = "brighella";
/// The lock every run of the machine holds.
pub const LOCK_FILE: &str = "brighella.lock";
/// The guest's folder for everything the robot brings (under the guest HOME).
pub const GUEST_DIR: &str = "brighella";

/// What the scenario brings into the machine (`[stand.deliver]`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Deliver {
    /// An AppImage of the application: a path, `~/` allowed, a `*` in the
    /// file name takes the NEWEST match (`~/build/x/out/*.AppImage`). It is
    /// started from the guest folder under its own file name (the robot
    /// tells the kind of the window by it).
    #[serde(default)]
    pub appimage: Option<String>,
    /// A distribution package (`.deb`, `.rpm`), the same way as `appimage`;
    /// installed with the description's `install_package`.
    #[serde(default)]
    pub package: Option<String>,
    /// The window binary in the guest after the package is installed
    /// (`/usr/lib/rexon/rexon-main-window`). Needed with `package`.
    #[serde(default)]
    pub run: Option<String>,
    /// Files and folders of the guest brought back before the machine goes
    /// down (`~/.cache/rexon/logs`, `/tmp/*.log`), under `collected/`.
    #[serde(default)]
    pub collect: Vec<String>,
    /// More files next to the scenario (plain file names: a display client,
    /// a wallpaper's media) brought into the guest folder beside it, where
    /// the scenario's relative paths find them.
    #[serde(default)]
    pub files: Vec<String>,
}

/// The description of a machine (`<vm>/brighella-vm.toml`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VmSpec {
    /// What the machine is, for the report ("LMDE 7 Cinnamon, live").
    pub name: String,
    /// The live ISO in the machine's folder (booted with `-boot d`).
    #[serde(default)]
    pub iso: Option<String>,
    /// The ISO's sha256 from the distribution's checksum file: checked
    /// before the first boot, the result remembered next to the ISO
    /// (`.<iso>.sha256-ok`, size and time) until the file changes.
    #[serde(default)]
    pub iso_sha256: Option<String>,
    /// A disk image in the folder, attached with `-snapshot`: the machine
    /// never writes into it.
    #[serde(default)]
    pub disk: Option<String>,
    /// UEFI firmware (OVMF) instead of the BIOS: a disk installed in UEFI
    /// mode (Fedora Atomic, openSUSE Aeon, Vanilla OS, NixOS with
    /// systemd-boot) boots only so. The variable store is a copy of the
    /// machine's `ovmf-vars.fd` (or the firmware's empty one) made for the
    /// run: the machine's own file is never written.
    #[serde(default)]
    pub uefi: bool,
    /// Direct boot instead of the ISO's boot loader: kernel and initrd in
    /// the folder and the kernel command line (a live ISO attached as CD).
    #[serde(default)]
    pub kernel: Option<String>,
    #[serde(default)]
    pub initrd: Option<String>,
    #[serde(default)]
    pub append: Option<String>,
    /// Memory, MiB.
    #[serde(default = "default_memory")]
    pub memory: u32,
    #[serde(default = "default_cpus")]
    pub cpus: u32,
    /// The guest screen, `[width, height]` (virtio-vga).
    #[serde(default = "default_resolution")]
    pub resolution: [u32; 2],
    /// How long the boot to a desktop may take, s.
    #[serde(default = "default_boot")]
    pub boot_seconds: u64,
    /// The screen is not looked at before this, s (boot loader, splash).
    #[serde(default = "default_settle")]
    pub settle_seconds: u64,
    /// The keys that open a terminal in the session (`ctrl+alt+t`), one
    /// combination per entry, QEMU key names joined with `+`.
    #[serde(default)]
    pub terminal: Vec<String>,
    /// Shell commands run in the guest once the agent is there: the
    /// programs the robot needs (`xdotool`, ImageMagick's `import`,
    /// tesseract with its languages). Each must succeed.
    #[serde(default)]
    pub setup: Vec<String>,
    /// How a delivered package is installed, `{file}` — its path.
    #[serde(default)]
    pub install_package: Option<String>,
    /// A robot built for this guest (a path in the folder) instead of the
    /// running one — for a system with an older C library.
    #[serde(default)]
    pub guest_robot: Option<String>,
    /// The guest's graphics: none (default) — `virtio-vga`, software GL in
    /// the guest; `"virgl"` (or `"gl"`) — `virtio-vga-gl` (OpenGL through
    /// the host's GPU, a render node in the guest: compositors that need
    /// EGL, niri and Hyprland, light the screen); `"venus"` — the same with
    /// Vulkan too (needs a host with Vulkan and qemu with venus). Rendered
    /// off screen on the host (`-display egl-headless`).
    #[serde(default)]
    pub gpu: Option<String>,
    /// A folder of the machine's folder with packages (`*.deb`, `*.rpm`)
    /// brought into the guest (`~/brighella/debs/`) BEFORE `setup`: what
    /// the robot needs, installed without the network (`setup = ["sudo
    /// apt-get install -y ./brighella/debs/*.deb"]`) — a live session has no
    /// package lists, and fetching them takes long on a slow line.
    #[serde(default)]
    pub debs: Option<String>,
    /// Guest folders kept between boots (`/var/cache/libdnf5` with dnf's
    /// `keepcache`): after the first `setup` that succeeds each is packed
    /// into `<vm>/cache/<path with _>.tgz`; later boots unpack it before
    /// `setup` — a slow line downloads packages and metadata once.
    #[serde(default)]
    pub cache: Vec<String>,
    /// The machine boots to a text console with a shell already logged in
    /// (an install ISO such as Arch's): the agent's line is typed there, no
    /// terminal keys; a still screen counts without a desktop's colours.
    #[serde(default)]
    pub console: bool,
    /// With `console`: the agent runs as this user, not root (made if
    /// missing, sudo without a password, lingering): what refuses root —
    /// uwsm — runs as a person's sessions do.
    #[serde(default)]
    pub console_user: Option<String>,
    /// With `gpu`: the host's render node that draws the guest
    /// (`"/dev/dri/renderD129"` — another GPU than qemu's first one).
    #[serde(default)]
    pub render_node: Option<String>,
}

/// A shell function `s CMD…` that runs CMD as root in a guest: as is for
/// root, `sudo -n` when it needs no password, else sudo with the empty
/// password of a live session's user (`setup`, which may grant more, runs
/// after the caches are unpacked).
const AS_ROOT: &str = "s() { if [ \"$(id -u)\" = 0 ]; then \"$@\"; elif sudo -n true 2>/dev/null; then sudo -n \"$@\"; else echo | sudo -S -p '' \"$@\"; fi; };";

/// The file of the machine's folder that keeps guest folder `guest`
/// (`/var/cache/libdnf5` → `cache/var_cache_libdnf5.tgz`).
pub fn cache_file(guest: &str) -> Option<String> {
    let name: String = guest
        .trim_matches('/')
        .chars()
        .map(|c| if c == '/' { '_' } else { c })
        .collect();
    (guest.starts_with('/') && !guest.contains("..") && plain_file_name(&name))
        .then(|| format!("cache/{name}.tgz"))
}

fn default_memory() -> u32 {
    4096
}
fn default_cpus() -> u32 {
    2
}
fn default_resolution() -> [u32; 2] {
    [1280, 800]
}
fn default_boot() -> u64 {
    300
}
fn default_settle() -> u64 {
    40
}

/// A machine name: a folder name, nothing that leaves `<vms>`.
pub fn check_vm_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "[stand] vm = \"{name}\": a folder name (letters, digits, - _ .)"
        ))
    }
}

/// The checks of `[stand] vm` and `[stand.deliver]` (with the scenario).
pub fn check_stand(
    vm: Option<&str>,
    deliver: Option<&Deliver>,
    desktop: Option<&str>,
) -> Result<(), String> {
    if let Some(v) = vm {
        check_vm_name(v)?;
        if let Some(d) = desktop.filter(|d| !crate::desktop_stand::SESSION_KINDS.contains(d)) {
            return Err(format!(
                "[stand] vm and desktop = \"{d}\": with a machine the desktop is its session's own ({})",
                crate::desktop_stand::SESSION_KINDS.join(", ")
            ));
        }
    }
    let Some(d) = deliver else {
        return Ok(());
    };
    if vm.is_none() {
        return Err("[stand.deliver] without [stand] vm: nothing to deliver to".into());
    }
    match (&d.appimage, &d.package) {
        (Some(_), Some(_)) => {
            return Err("[stand.deliver]: appimage or package, not both".into());
        }
        (None, Some(_)) if d.run.is_none() => {
            return Err("[stand.deliver] package needs run (the window binary it installs)".into());
        }
        (Some(_), _) if d.run.is_some() => {
            return Err("[stand.deliver] run is for a package (an AppImage runs itself)".into());
        }
        _ => {}
    }
    for p in d.appimage.iter().chain(&d.package) {
        if p.trim().is_empty() {
            return Err("[stand.deliver]: an empty path".into());
        }
    }
    if let Some(r) = &d.run {
        if !r.starts_with('/') {
            return Err(format!("[stand.deliver] run = \"{r}\": an absolute path"));
        }
    }
    for f in &d.files {
        if !plain_file_name(f) {
            return Err(format!(
                "[stand.deliver] files \"{f}\": a plain file name next to the scenario"
            ));
        }
    }
    for c in &d.collect {
        let rest = c
            .strip_prefix("~/")
            .or_else(|| c.strip_prefix('/'))
            .ok_or_else(|| format!("[stand.deliver] collect \"{c}\": ~/… or /…"))?;
        if rest.is_empty()
            || rest.split('/').any(|p| p == ".." || p.is_empty())
            || c.contains(['\'', '"', '`', '$', '\\', '\n'])
        {
            return Err(format!("[stand.deliver] collect \"{c}\": a plain path"));
        }
    }
    Ok(())
}

/// Parses and checks a machine description.
pub fn parse_spec(text: &str) -> Result<VmSpec, String> {
    let s: VmSpec = toml::from_str(text).map_err(|e| format!("{SPEC_FILE}: {e}"))?;
    if s.iso.is_none() && s.disk.is_none() && s.kernel.is_none() {
        return Err(format!("{SPEC_FILE}: iso, disk or kernel"));
    }
    if s.kernel.is_some() != s.initrd.is_some() {
        return Err(format!("{SPEC_FILE}: kernel and initrd together"));
    }
    for f in [
        &s.iso,
        &s.disk,
        &s.kernel,
        &s.initrd,
        &s.guest_robot,
        &s.debs,
    ]
    .into_iter()
    .flatten()
    {
        if f.is_empty() || f.starts_with('/') || f.split('/').any(|p| p == "..") {
            return Err(format!(
                "{SPEC_FILE}: \"{f}\" is a file of the machine's folder"
            ));
        }
    }
    if let Some(h) = &s.iso_sha256 {
        if h.len() != 64 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("{SPEC_FILE}: iso_sha256 is 64 hex digits"));
        }
    }
    if (s.terminal.is_empty() && !s.console) || s.terminal.iter().any(|k| qcodes(k).is_none()) {
        return Err(format!(
            "{SPEC_FILE}: terminal = [\"ctrl+alt+t\"] (QEMU key names joined with +), or console = true"
        ));
    }
    if let Some(u) = &s.console_user {
        let ok = !u.is_empty()
            && u.len() <= 31
            && u.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && u.starts_with(|c: char| c.is_ascii_lowercase());
        if !ok || !s.console {
            return Err(format!(
                "{SPEC_FILE}: console_user = \"name\" (lowercase letters, digits, -) with console = true"
            ));
        }
    }
    if !(256..=65536).contains(&s.memory) || !(1..=64).contains(&s.cpus) {
        return Err(format!("{SPEC_FILE}: memory 256…65536 MiB, cpus 1…64"));
    }
    if let Some(g) = &s.gpu {
        if !matches!(g.as_str(), "virgl" | "gl" | "venus") {
            return Err(format!("{SPEC_FILE}: gpu = \"virgl\" or \"venus\""));
        }
    }
    if let Some(n) = &s.render_node {
        if s.gpu.is_none() || !n.starts_with("/dev/dri/") {
            return Err(format!(
                "{SPEC_FILE}: render_node = \"/dev/dri/renderD…\" with gpu"
            ));
        }
    }
    if s.resolution[0] < 640 || s.resolution[1] < 480 {
        return Err(format!("{SPEC_FILE}: resolution at least [640, 480]"));
    }
    if let Some(t) = &s.install_package {
        if !t.contains("{file}") {
            return Err(format!("{SPEC_FILE}: install_package needs {{file}}"));
        }
    }
    Ok(s)
}

/// Where distributions put the OVMF firmware code (4 MiB build first).
pub const OVMF_CODE: [&str; 4] = [
    "/usr/share/edk2/x64/OVMF_CODE.4m.fd",
    "/usr/share/edk2/ovmf/OVMF_CODE.fd",
    "/usr/share/OVMF/OVMF_CODE_4M.fd",
    "/usr/share/OVMF/OVMF_CODE.fd",
];
/// The empty variable store next to each [`OVMF_CODE`].
pub const OVMF_VARS: [&str; 4] = [
    "/usr/share/edk2/x64/OVMF_VARS.4m.fd",
    "/usr/share/edk2/ovmf/OVMF_VARS.fd",
    "/usr/share/OVMF/OVMF_VARS_4M.fd",
    "/usr/share/OVMF/OVMF_VARS.fd",
];
/// The run's copy of the variable store (in the run folder).
pub const OVMF_VARS_COPY: &str = "ovmf-vars.fd";

fn ovmf_code() -> Option<String> {
    OVMF_CODE
        .iter()
        .find(|p| Path::new(p).is_file())
        .map(|p| p.to_string())
}

/// The variable store a run starts from: the machine's own (`ovmf-vars.fd`
/// in its folder: its boot entries) or the firmware's empty one next to
/// `code` (the firmware code found, see [`OVMF_CODE`]).
pub fn ovmf_vars_source(dir: &Path, code: Option<&str>) -> Option<PathBuf> {
    let own = dir.join(OVMF_VARS_COPY);
    if own.is_file() {
        return Some(own);
    }
    let i = OVMF_CODE.iter().position(|p| Some(*p) == code)?;
    Some(PathBuf::from(OVMF_VARS[i])).filter(|p| p.is_file())
}

/// Copies the variable store a run starts from into the run folder
/// (writable, the firmware writes its boot entries there) and says where it
/// came from. The machine's own `ovmf-vars.fd` is only read. `code` — the
/// firmware code found on this machine.
pub fn prepare_uefi_vars(
    dir: &Path,
    run_dir: &Path,
    code: Option<&str>,
) -> Result<PathBuf, String> {
    if code.is_none() {
        return Err(format!(
            "uefi = true: no OVMF firmware on this machine (looked for {}; package edk2-ovmf or ovmf)",
            OVMF_CODE[0]
        ));
    }
    let src = ovmf_vars_source(dir, code).ok_or_else(|| {
        format!(
            "uefi = true: no variable store — neither {} nor the firmware's empty one next to {}",
            dir.join(OVMF_VARS_COPY).display(),
            code.unwrap_or_default()
        )
    })?;
    let copy = run_dir.join(OVMF_VARS_COPY);
    std::fs::copy(&src, &copy)
        .map_err(|e| format!("{} → {}: {e}", src.display(), copy.display()))?;
    std::fs::set_permissions(&copy, std::os::unix::fs::PermissionsExt::from_mode(0o644))
        .map_err(|e| format!("{}: {e}", copy.display()))?;
    Ok(src)
}

/// The run's throw-away layer over the machine's disk (in the run folder)
/// when the scenario reboots the machine.
pub const RUN_DISK: &str = "run-disk.qcow2";

/// The qemu command line (without the binary): user networking only,
/// nothing forwarded from the host into the guest, the disk read-only
/// through `-snapshot`, no window.
pub fn qemu_args(spec: &VmSpec, dir: &Path, run: &Path, label: &str) -> Vec<String> {
    qemu_args_with(spec, dir, run, label, false)
}

/// [`qemu_args`]; `layer` — the disk is the run's own layer over the
/// machine's disk ([`RUN_DISK`], made by [`layer_args`]) instead of
/// `-snapshot`: a scenario that reboots the machine keeps what the guest
/// wrote across the boot (an rpm-ostree deployment), and the machine's
/// disk is still never written.
pub fn qemu_args_with(
    spec: &VmSpec,
    dir: &Path,
    run: &Path,
    label: &str,
    layer: bool,
) -> Vec<String> {
    let f = |n: &str| dir.join(n).to_string_lossy().into_owned();
    let r = |n: &str| run.join(n).to_string_lossy().into_owned();
    let mut a: Vec<String> = vec![
        "-name".into(),
        format!("brighella-{label}"),
        "-enable-kvm".into(),
        "-machine".into(),
        "q35".into(),
        "-cpu".into(),
        "host".into(),
        "-smp".into(),
        spec.cpus.to_string(),
        "-m".into(),
        spec.memory.to_string(),
    ];
    // A GL device shares the guest memory with the host's renderer.
    if spec.gpu.is_some() {
        a.extend([
            "-object".into(),
            format!(
                "memory-backend-memfd,id=mem0,size={}M,share=on",
                spec.memory
            ),
            "-machine".into(),
            "memory-backend=mem0".into(),
        ]);
    }
    a.extend(["-no-user-config".into(), "-nodefaults".into()]);
    if spec.uefi {
        a.push("-drive".into());
        a.push(format!(
            "if=pflash,format=raw,readonly=on,file={}",
            ovmf_code().unwrap_or_else(|| OVMF_CODE[0].to_string())
        ));
        a.push("-drive".into());
        a.push(format!("if=pflash,format=raw,file={}", r(OVMF_VARS_COPY)));
    }
    if let Some(d) = &spec.disk {
        a.push("-drive".into());
        if layer {
            a.push(format!("file={},if=virtio,format=qcow2", r(RUN_DISK)));
        } else {
            a.push(format!("file={},if=virtio,format=qcow2", f(d)));
            a.push("-snapshot".into());
        }
    }
    if let Some(i) = &spec.iso {
        a.push("-drive".into());
        a.push(format!(
            "file={},media=cdrom,readonly=on,if=none,id=cd0",
            f(i)
        ));
        a.push("-device".into());
        // A kernel given directly boots first; otherwise the CD.
        a.push(if spec.kernel.is_some() {
            "ide-cd,drive=cd0".into()
        } else {
            "ide-cd,drive=cd0,bootindex=0".into()
        });
    }
    if let (Some(k), Some(i)) = (&spec.kernel, &spec.initrd) {
        a.extend(["-kernel".into(), f(k), "-initrd".into(), f(i)]);
        if let Some(ap) = &spec.append {
            a.extend(["-append".into(), ap.clone()]);
        }
    }
    a.extend([
        "-device".into(),
        match spec.gpu.as_deref() {
            Some(g) => format!(
                "virtio-vga-gl,xres={},yres={},blob=on,hostmem=2G{}",
                spec.resolution[0],
                spec.resolution[1],
                if g == "venus" { ",venus=on" } else { "" }
            ),
            None => format!(
                "virtio-vga,xres={},yres={}",
                spec.resolution[0], spec.resolution[1]
            ),
        },
        "-device".into(),
        "qemu-xhci,id=xhci".into(),
        "-device".into(),
        "usb-tablet,bus=xhci.0".into(),
        "-device".into(),
        "usb-kbd,bus=xhci.0".into(),
        // User networking: the guest reaches out (packages) and 10.0.2.2,
        // nothing on the host listens for the guest but the robot's channel.
        "-netdev".into(),
        "user,id=n0".into(),
        "-device".into(),
        "virtio-net-pci,netdev=n0".into(),
        "-display".into(),
        match (&spec.gpu, &spec.render_node) {
            (Some(_), Some(node)) => format!("egl-headless,rendernode={node}"),
            (Some(_), None) => "egl-headless".into(),
            (None, _) => "none".into(),
        },
        "-vnc".into(),
        format!("unix:{}", r("vnc.sock")),
        "-qmp".into(),
        format!("unix:{},server=on,wait=off", r("qmp.sock")),
        "-serial".into(),
        format!("file:{}", r("serial.log")),
        "-pidfile".into(),
        r("qemu.pid"),
    ]);
    a
}

/// The `qemu-img` arguments that make the run's layer ([`RUN_DISK`]) over
/// the machine's disk: writes go into the layer, the disk is only read.
pub fn layer_args(dir: &Path, run: &Path, disk: &str) -> Vec<String> {
    vec![
        "create".into(),
        "-q".into(),
        "-f".into(),
        "qcow2".into(),
        "-b".into(),
        dir.join(disk).to_string_lossy().into_owned(),
        "-F".into(),
        "qcow2".into(),
        run.join(RUN_DISK).to_string_lossy().into_owned(),
    ]
}

/// Whether a running qemu (its argv and working folder) uses this machine:
/// its folder, or a file of it, named on the command line, or started in
/// the folder with relative paths (`~/VMs/lmde/start-vm.sh` does that).
pub fn qemu_uses(argv: &[String], cwd: Option<&Path>, dir: &Path, files: &[PathBuf]) -> bool {
    let is_qemu = argv.first().is_some_and(|a| {
        Path::new(a)
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("qemu-system"))
    });
    if !is_qemu {
        return false;
    }
    if cwd.is_some_and(|c| c == dir) {
        return true;
    }
    let d = dir.to_string_lossy();
    let d = d.trim_end_matches('/');
    let in_dir = |a: &str| {
        a.match_indices(d).any(|(i, _)| {
            let rest = &a[i + d.len()..];
            rest.is_empty() || rest.starts_with('/') || rest.starts_with(',')
        })
    };
    argv.iter()
        .skip(1)
        .any(|a| in_dir(a) || files.iter().any(|f| a.contains(&*f.to_string_lossy())))
}

/// The qemu processes of somebody else that use this machine: `(pid, argv)`.
pub fn foreign_qemu(dir: &Path, files: &[PathBuf]) -> Vec<(u32, String)> {
    let mut found = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return found;
    };
    for e in rd.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let argv: Vec<String> = raw
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect();
        let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).ok();
        if qemu_uses(&argv, cwd.as_deref(), dir, files) {
            found.push((pid, argv.join(" ")));
        }
    }
    found
}

/// QEMU key names of one combination (`ctrl+alt+t`), `None` for an
/// unknown name.
pub fn qcodes(combo: &str) -> Option<Vec<String>> {
    const NAMED: &[&str] = &[
        "ctrl",
        "ctrl_r",
        "alt",
        "alt_r",
        "shift",
        "shift_r",
        "meta_l",
        "meta_r",
        "ret",
        "esc",
        "tab",
        "spc",
        "backspace",
        "delete",
        "up",
        "down",
        "left",
        "right",
        "home",
        "end",
        "f1",
        "f2",
        "f3",
        "f4",
        "f5",
        "f10",
        "f11",
        "f12",
        "menu",
    ];
    let keys: Vec<String> = combo.split('+').map(|k| k.trim().to_lowercase()).collect();
    keys.iter()
        .all(|k| {
            NAMED.contains(&k.as_str())
                || (k.len() == 1 && k.chars().all(|c| c.is_ascii_alphanumeric()))
        })
        .then_some(keys)
}

/// The keys that type one character on a US layout: `None` — the
/// character cannot be typed (the typed line is plain ASCII).
pub fn char_keys(ch: char) -> Option<Vec<&'static str>> {
    const PLAIN: &[(char, &str)] = &[
        (' ', "spc"),
        ('-', "minus"),
        ('=', "equal"),
        ('/', "slash"),
        ('.', "dot"),
        (',', "comma"),
        (';', "semicolon"),
        ('\'', "apostrophe"),
        ('[', "bracket_left"),
        (']', "bracket_right"),
        ('\\', "backslash"),
        ('`', "grave_accent"),
    ];
    const SHIFTED: &[(char, &str)] = &[
        ('_', "minus"),
        ('+', "equal"),
        ('?', "slash"),
        ('>', "dot"),
        ('<', "comma"),
        (':', "semicolon"),
        ('"', "apostrophe"),
        ('{', "bracket_left"),
        ('}', "bracket_right"),
        ('|', "backslash"),
        ('~', "grave_accent"),
        ('!', "1"),
        ('@', "2"),
        ('#', "3"),
        ('$', "4"),
        ('%', "5"),
        ('^', "6"),
        ('&', "7"),
        ('*', "8"),
        ('(', "9"),
        (')', "0"),
    ];
    const LETTERS: &str = "abcdefghijklmnopqrstuvwxyz0123456789";
    if let Some((_, k)) = PLAIN.iter().find(|(c, _)| *c == ch) {
        return Some(vec![k]);
    }
    if let Some((_, k)) = SHIFTED.iter().find(|(c, _)| *c == ch) {
        return Some(vec!["shift", k]);
    }
    let lower = ch.to_ascii_lowercase();
    let i = LETTERS.find(lower)?;
    let k = &LETTERS[i..i + 1];
    if ch.is_ascii_uppercase() {
        Some(vec!["shift", k])
    } else {
        Some(vec![k])
    }
}

/// The one line typed into the guest's terminal: fetch the agent from the
/// channel and start it in a session of its own, then close the terminal.
pub fn bootstrap_line(port: u16) -> String {
    format!(
        "setsid bash -c \"$(curl -s http://10.0.2.2:{port}/a)\" >/dev/null 2>&1 < /dev/null & sleep 2; exit"
    )
}

/// What a root console runs for a machine with `console_user` (served by
/// the channel as `/f/console-user.sh`): the user, made with sudo without a
/// password if missing and lingering, runs the agent in a login shell;
/// everything after — `setup`, the robot — runs as them.
pub fn console_user_script(port: u16, user: &str) -> String {
    format!(
        "id {user} >/dev/null 2>&1 || useradd -m -G wheel {user}\n\
         echo '{user} ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/zz-{user}\n\
         loginctl enable-linger {user}\n\
         su - {user} -c 'export XDG_RUNTIME_DIR=/run/user/$(id -u); setsid bash -c \"$(curl -s http://10.0.2.2:{port}/a)\" >/dev/null 2>&1 < /dev/null &'\n"
    )
}

/// The short line typed on that console (long lines typed on a console
/// lose keys to auto-repeat): the script above, fetched and run.
pub fn console_user_line(port: u16) -> String {
    format!("curl -s http://10.0.2.2:{port}/f/console-user.sh | sh; clear")
}

/// The guest agent: asks the channel for the next command, runs it, posts
/// the output and the exit code back.
pub fn agent_script(port: u16) -> String {
    format!(
        r#"H=http://10.0.2.2:{port}
while :; do
  c=$(curl -s --max-time 10 "$H/cmd") || {{ sleep 1; continue; }}
  if [ -z "$c" ]; then sleep 1; continue; fi
  id=${{c%%$'\n'*}}; id=${{id#\#ID }}
  printf '%s\n' "${{c#*$'\n'}}" > /tmp/brighella-cmd.sh
  (bash /tmp/brighella-cmd.sh 2>&1; echo "__EXIT=$?") | curl -s --data-binary @- "$H/out/$id" >/dev/null
done
"#
    )
}

/// `~/x` → the home, a `*` in the last part: the newest match.
pub fn newest_match(pattern: &str, home: &Path) -> Result<PathBuf, String> {
    let p = match pattern.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(pattern),
    };
    let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return Err(format!("{pattern}: no file name"));
    };
    if !name.contains('*') {
        return if p.is_file() {
            Ok(p)
        } else {
            Err(format!("{}: not found", p.display()))
        };
    }
    let dir = p.parent().unwrap_or(Path::new("/"));
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for e in std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten()
    {
        let n = e.file_name().to_string_lossy().into_owned();
        if !glob_match(&name, &n) {
            continue;
        }
        let Ok(md) = e.metadata() else { continue };
        if !md.is_file() {
            continue;
        }
        let t = md.modified().unwrap_or(std::time::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(bt, _)| t > *bt) {
            best = Some((t, e.path()));
        }
    }
    best.map(|(_, p)| p)
        .ok_or_else(|| format!("{pattern}: nothing matches"))
}

/// `*` — any run of characters (none too); everything else as it is.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !name.starts_with(first) || name.len() < first.len() + last.len() || !name.ends_with(last) {
        return false;
    }
    let mut rest = &name[first.len()..name.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(i) => rest = &rest[i + mid.len()..],
            None => return false,
        }
    }
    true
}

/// A distribution package by its file name (`.deb`, `.rpm`); anything else
/// is run as it is (an AppImage).
pub fn is_package_file(p: &Path) -> bool {
    p.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("deb") || e.eq_ignore_ascii_case("rpm"))
}

/// A file name safe to put on a guest command line and in a URL.
pub fn plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
}

/// A guest path of `collect` as the guest shell spells it (`~/` → `$HOME/`).
fn guest_path(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => format!("\"$HOME\"/{rest}"),
        None => p.to_string(),
    }
}

/// Whether a screen shows a still graphical desktop: enough colours (not a
/// text console) and the same as the previous look (the boot is over).
pub fn screen_signature(img: &crate::visual_compare::Rgba) -> (Vec<u8>, usize) {
    let (w, h) = (img.width as usize, img.height as usize);
    let mut sig = Vec::with_capacity(64 * 40);
    let mut colours = std::collections::HashSet::new();
    for gy in 0..40 {
        for gx in 0..64 {
            let x = gx * w / 64 + w / 128;
            let y = gy * h / 40 + h / 80;
            let i = (y.min(h - 1) * w + x.min(w - 1)) * 4;
            let px = &img.data[i..i + 3];
            sig.push(((px[0] as u32 + px[1] as u32 + px[2] as u32) / 3) as u8);
        }
    }
    for y in (0..h).step_by(3) {
        for x in (0..w).step_by(3) {
            let i = (y * w + x) * 4;
            colours.insert(u32::from_le_bytes([
                img.data[i],
                img.data[i + 1],
                img.data[i + 2],
                0,
            ]));
            if colours.len() > 4096 {
                break;
            }
        }
    }
    (sig, colours.len())
}

/// Two signatures of [`screen_signature`] show the same screen (a clock
/// that ticks in a panel is allowed).
pub fn same_screen(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .filter(|(x, y)| x.abs_diff(**y) > 12)
            .count()
            <= a.len() / 200
}

// ─────────────────────────────────────────────────────────────────────────────
// QMP
// ─────────────────────────────────────────────────────────────────────────────

struct Qmp {
    r: BufReader<std::os::unix::net::UnixStream>,
    w: std::os::unix::net::UnixStream,
    size: [u32; 2],
    /// The machine's VNC socket (next to QMP's): the picture when QMP has
    /// none (a GL device shown through egl-headless).
    vnc: PathBuf,
    /// The names of the events read between answers (`RESET`, `SHUTDOWN`),
    /// oldest first, until [`Qmp::take_events`].
    events: Vec<String>,
}

/// The name of a QMP event line (`{"event": "RESET", …}`), `None` for an
/// answer.
pub fn qmp_event(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    v.get("event")?.as_str().map(str::to_string)
}

/// One full frame from a qemu VNC socket (RFB 3.8, no authentication, raw
/// 32-bit pixels) into a PNG.
fn vnc_grab(sock: &Path, file: &Path) -> Result<(), String> {
    use std::io::Read as _;
    let mut s = std::os::unix::net::UnixStream::connect(sock).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(20)))
        .map_err(|e| e.to_string())?;
    let mut w = s.try_clone().map_err(|e| e.to_string())?;
    let mut rx = |n: usize| -> Result<Vec<u8>, String> {
        let mut b = vec![0u8; n];
        s.read_exact(&mut b).map_err(|e| e.to_string())?;
        Ok(b)
    };
    let _version = rx(12)?;
    w.write_all(b"RFB 003.008\n").map_err(|e| e.to_string())?;
    let n = rx(1)?[0] as usize;
    if !rx(n)?.contains(&1) {
        return Err("no security type None".into());
    }
    w.write_all(&[1]).map_err(|e| e.to_string())?;
    if rx(4)? != [0, 0, 0, 0] {
        return Err("security handshake failed".into());
    }
    w.write_all(&[1]).map_err(|e| e.to_string())?;
    let init = rx(24)?;
    let (mut width, mut height) = (
        u16::from_be_bytes([init[0], init[1]]) as usize,
        u16::from_be_bytes([init[2], init[3]]) as usize,
    );
    let name_len = u32::from_be_bytes([init[20], init[21], init[22], init[23]]) as usize;
    rx(name_len)?;
    // 32 bpp, depth 24, little endian, true colour, red at 16, green 8, blue 0.
    let mut msg = vec![
        0u8, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0,
    ];
    msg.extend([2, 0, 0, 1, 0, 0, 0, 0]); // SetEncodings: Raw only
    msg.extend([3, 0, 0, 0, 0, 0]);
    msg.extend((width as u16).to_be_bytes());
    msg.extend((height as u16).to_be_bytes());
    w.write_all(&msg).map_err(|e| e.to_string())?;
    let mut fb = vec![0u8; width * height * 4];
    let mut got = 0;
    while got < width * height {
        match rx(1)?[0] {
            0 => {}
            2 => continue, // bell
            t => return Err(format!("VNC message {t}")),
        }
        let h = rx(3)?;
        for _ in 0..u16::from_be_bytes([h[1], h[2]]) {
            let r = rx(12)?;
            let v = |i: usize| u16::from_be_bytes([r[i], r[i + 1]]) as usize;
            let (x, y, rw, rh) = (v(0), v(2), v(4), v(6));
            let enc = i32::from_be_bytes([r[8], r[9], r[10], r[11]]);
            if enc != 0 {
                return Err(format!("VNC encoding {enc}"));
            }
            let data = rx(rw * rh * 4)?;
            if x + rw > width || y + rh > height {
                (width, height) = ((x + rw).max(width), (y + rh).max(height));
                fb.resize(width * height * 4, 0);
            }
            for row in 0..rh {
                let o = ((y + row) * width + x) * 4;
                fb[o..o + rw * 4].copy_from_slice(&data[row * rw * 4..(row + 1) * rw * 4]);
            }
            got += rw * rh;
        }
    }
    let mut img = image::RgbaImage::new(width as u32, height as u32);
    for (i, p) in img.pixels_mut().enumerate() {
        let b = &fb[i * 4..i * 4 + 4];
        *p = image::Rgba([b[2], b[1], b[0], 255]);
    }
    img.save(file).map_err(|e| e.to_string())
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

impl Qmp {
    fn connect(sock: &Path, size: [u32; 2]) -> Result<Qmp, String> {
        let s = std::os::unix::net::UnixStream::connect(sock)
            .map_err(|e| format!("{}: {e}", sock.display()))?;
        s.set_read_timeout(Some(Duration::from_secs(60)))
            .map_err(|e| e.to_string())?;
        let mut q = Qmp {
            r: BufReader::new(s.try_clone().map_err(|e| e.to_string())?),
            w: s,
            size,
            vnc: sock.with_file_name("vnc.sock"),
            events: Vec::new(),
        };
        let mut greeting = String::new();
        q.r.read_line(&mut greeting).map_err(|e| e.to_string())?;
        q.cmd("qmp_capabilities", "{}")?;
        Ok(q)
    }

    /// One command; `args` — a JSON object. Events in between are skipped.
    fn cmd(&mut self, name: &str, args: &str) -> Result<String, String> {
        writeln!(
            self.w,
            "{{\"execute\":{},\"arguments\":{args}}}",
            json_str(name)
        )
        .map_err(|e| format!("qmp {name}: {e}"))?;
        loop {
            let mut l = String::new();
            if self
                .r
                .read_line(&mut l)
                .map_err(|e| format!("qmp {name}: {e}"))?
                == 0
            {
                return Err(format!("qmp {name}: the connection closed"));
            }
            if let Some(e) = qmp_event(&l) {
                self.events.push(e);
                continue;
            }
            if l.contains("\"return\"") {
                return Ok(l);
            }
            if l.contains("\"error\"") {
                return Err(format!("qmp {name}: {}", l.trim()));
            }
        }
    }

    /// The events read so far (and forgets them); a `query-status` first
    /// reads what came since the last command.
    fn take_events(&mut self) -> Result<Vec<String>, String> {
        self.cmd("query-status", "{}")?;
        Ok(std::mem::take(&mut self.events))
    }

    /// The screen into a PNG. A 3D GPU drawn through egl-headless leaves
    /// QMP with "no surface" while VNC still gets the frames: then VNC.
    fn screendump(&mut self, file: &Path) -> Result<(), String> {
        let r = self
            .cmd(
                "screendump",
                &format!(
                    "{{\"filename\":{},\"format\":\"png\"}}",
                    json_str(&file.to_string_lossy())
                ),
            )
            .map(|_| ());
        match r {
            // egl-headless: QMP has no surface, VNC reads the GL scanout.
            Err(e) if e.contains("no surface") && self.vnc.exists() => {
                vnc_grab(&self.vnc, file).map_err(|v| format!("{e}; vnc: {v}"))
            }
            r => r,
        }
    }

    /// A left click at screen pixel (x, y): the USB tablet's absolute axes
    /// (0…32767 over the screen).
    fn click(&mut self, x: u32, y: u32) -> Result<(), String> {
        let (ax, ay) = tablet_axes(x, y, self.size);
        self.cmd(
            "input-send-event",
            &format!(
                "{{\"events\":[{{\"type\":\"abs\",\"data\":{{\"axis\":\"x\",\"value\":{ax}}}}},{{\"type\":\"abs\",\"data\":{{\"axis\":\"y\",\"value\":{ay}}}}}]}}"
            ),
        )?;
        std::thread::sleep(Duration::from_millis(150));
        for down in [true, false] {
            self.cmd(
                "input-send-event",
                &format!(
                    "{{\"events\":[{{\"type\":\"btn\",\"data\":{{\"down\":{down},\"button\":\"left\"}}}}]}}"
                ),
            )?;
            std::thread::sleep(Duration::from_millis(80));
        }
        Ok(())
    }

    /// A guest's input request: what was done ("clicked x y"), or why not.
    /// OCR screens are kept in `dir` as `ocr-<id>.png`.
    fn give(&mut self, input: &HostInput, dir: &Path, id: u64) -> Result<String, String> {
        match input {
            HostInput::Click(x, y) => self.click(*x, *y).map(|_| format!("clicked {x} {y}")),
            HostInput::Keys(combos) => {
                for c in combos {
                    let k: Vec<&str> = c.iter().map(|x| x.as_str()).collect();
                    self.keys(&k)?;
                    std::thread::sleep(Duration::from_millis(250));
                }
                Ok(format!(
                    "pressed {}",
                    combos
                        .iter()
                        .map(|c| c.join("+"))
                        .collect::<Vec<_>>()
                        .join(" ")
                ))
            }
            HostInput::ClickText(text) => {
                let shot = dir.join(format!("ocr-{id}.png"));
                self.screendump(&shot)?;
                let (x, y) = ocr_screen(&shot, text)?;
                self.click(x, y)?;
                Ok(format!(
                    "clicked {x} {y} (read «{text}» on {})",
                    shot.display()
                ))
            }
        }
    }

    fn keys(&mut self, keys: &[&str]) -> Result<(), String> {
        let list: Vec<String> = keys
            .iter()
            .map(|k| format!("{{\"type\":\"qcode\",\"data\":{}}}", json_str(k)))
            .collect();
        self.cmd(
            "send-key",
            &format!("{{\"keys\":[{}],\"hold-time\":40}}", list.join(",")),
        )
        .map(|_| ())
    }

    fn type_text(&mut self, text: &str) -> Result<(), String> {
        for ch in text.chars() {
            let k = char_keys(ch).ok_or_else(|| format!("cannot type {ch:?}"))?;
            self.keys(&k)?;
            std::thread::sleep(Duration::from_millis(15));
        }
        Ok(())
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The channel: a small HTTP server the guest agent talks to
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct ChanState {
    agent: String,
    queue: Vec<(String, String)>,
    outputs: BTreeMap<String, Vec<u8>>,
    files: BTreeMap<String, PathBuf>,
    uploads: BTreeMap<String, PathBuf>,
    upload_dir: PathBuf,
    last_poll: Option<Instant>,
    /// Input the guest asked for (`POST /click`, `/keys`, `/click-text`):
    /// the host gives it while it waits for a command ([`Channel::exec`]).
    clicks: Vec<(u64, HostInput)>,
    /// What each input did, for the guest's answer.
    said: BTreeMap<u64, String>,
    next_click: u64,
    clicked: BTreeMap<u64, bool>,
}

struct Channel {
    port: u16,
    st: Arc<(Mutex<ChanState>, Condvar)>,
    next: u32,
}

fn http_reply(s: &mut TcpStream, code: &str, body: &[u8]) {
    let _ = write!(
        s,
        "HTTP/1.0 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(body);
}

/// Screen pixel → the USB tablet's absolute axes (0…32767).
pub fn tablet_axes(x: u32, y: u32, size: [u32; 2]) -> (u32, u32) {
    let f = |v: u32, n: u32| {
        (v.min(n.saturating_sub(1)) as u64 * 32767 / n.saturating_sub(1).max(1) as u64) as u32
    };
    (f(x, size[0]), f(y, size[1]))
}

/// Input a guest asks its host for.
#[derive(Debug, Clone, PartialEq)]
pub enum HostInput {
    /// A left click at screen pixels (x, y).
    Click(u32, u32),
    /// Key combinations pressed one after another (QMP qcodes).
    Keys(Vec<Vec<String>>),
    /// A click at the middle of words read on the screen (OCR).
    ClickText(String),
}

/// `POST /keys` body: combinations separated by spaces ("meta_l+n tab ret").
pub fn parse_keys(body: &str) -> Option<Vec<Vec<String>>> {
    let combos: Vec<Vec<String>> = body.split_whitespace().map(qcodes).collect::<Option<_>>()?;
    (!combos.is_empty() && combos.len() <= 64).then_some(combos)
}

/// The words of one phrase as OCR compares them: lower case, letters and
/// digits only.
fn ocr_words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// A word OCR read and its box (x, y, w, h).
type OcrWord = (String, [u32; 4]);

/// Where a phrase is in tesseract's TSV (`tesseract img - tsv`): the middle
/// of its words' box on one line, in the image's pixels divided by `scale`.
pub fn ocr_find(tsv: &str, phrase: &str, scale: u32) -> Option<(u32, u32)> {
    let want = ocr_words(phrase);
    if want.is_empty() {
        return None;
    }
    // (block, par, line) → words with boxes, in reading order
    let mut lines: BTreeMap<(u32, u32, u32), Vec<OcrWord>> = BTreeMap::new();
    for row in tsv.lines().skip(1) {
        let f: Vec<&str> = row.split('\t').collect();
        if f.len() < 12 || f[0] != "5" {
            continue;
        }
        let n = |i: usize| f[i].trim().parse::<u32>().ok();
        let (Some(b), Some(p), Some(l), Some(x), Some(y), Some(w), Some(h)) =
            (n(2), n(3), n(4), n(6), n(7), n(8), n(9))
        else {
            continue;
        };
        let word = ocr_words(f[11]).concat();
        if !word.is_empty() {
            lines
                .entry((b, p, l))
                .or_default()
                .push((word, [x, y, w, h]));
        }
    }
    for words in lines.values() {
        if words.len() < want.len() {
            continue;
        }
        for i in 0..=words.len() - want.len() {
            if words[i..i + want.len()]
                .iter()
                .zip(&want)
                .all(|((w, _), x)| w == x)
            {
                let bx = words[i..i + want.len()].iter().map(|(_, b)| b);
                let x0 = bx.clone().map(|b| b[0]).min()?;
                let y0 = bx.clone().map(|b| b[1]).min()?;
                let x1 = bx.clone().map(|b| b[0] + b[2]).max()?;
                let y1 = bx.map(|b| b[1] + b[3]).max()?;
                let s = scale.max(1);
                return Some(((x0 + x1) / 2 / s, (y0 + y1) / 2 / s));
            }
        }
    }
    None
}

/// Reads a screen with tesseract (English and Russian), the picture scaled
/// twice for the small type of a desktop: where `text` is.
fn ocr_screen(shot: &Path, text: &str) -> Result<(u32, u32), String> {
    let big = shot.with_extension("x2.png");
    let scaled = Command::new("magick")
        .arg(shot)
        .args(["-resize", "200%"])
        .arg(&big)
        .status()
        .is_ok_and(|s| s.success());
    let (img, scale) = if scaled {
        (&big, 2)
    } else {
        (&shot.to_path_buf(), 1)
    };
    let out = Command::new("tesseract")
        .arg(img)
        .args(["-", "-l", "eng+rus", "--psm", "11", "tsv"])
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("tesseract: {e}"))?;
    let tsv = String::from_utf8_lossy(&out.stdout);
    let _ = std::fs::write(shot.with_extension("tsv"), tsv.as_bytes());
    ocr_find(&tsv, text, scale)
        .or_else(|| {
            // psm 11 cuts lines into single words: try the page layout too
            let o = Command::new("tesseract")
                .arg(img)
                .args(["-", "-l", "eng+rus", "tsv"])
                .stderr(Stdio::null())
                .output()
                .ok()?;
            ocr_find(&String::from_utf8_lossy(&o.stdout), text, scale)
        })
        .ok_or_else(|| format!("«{text}» is not read on the screen ({})", shot.display()))
}

/// "x y" of a click: screen pixels.
pub fn parse_click(body: &str) -> Option<(u32, u32)> {
    let mut it = body.split_whitespace();
    let x = it.next()?.parse().ok()?;
    let y = it.next()?.parse().ok()?;
    it.next().is_none().then_some((x, y))
}

fn serve_one(mut s: TcpStream, st: &Arc<(Mutex<ChanState>, Condvar)>) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(120)));
    let mut r = BufReader::new(match s.try_clone() {
        Ok(c) => c,
        Err(_) => return,
    });
    let mut first = String::new();
    if r.read_line(&mut first).is_err() {
        return;
    }
    let mut len: u64 = 0;
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut it = first.split_whitespace();
    let (method, path) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
    let (lock, cv) = &**st;
    match (method, path) {
        ("GET", "/a") => {
            let body = lock.lock().map(|g| g.agent.clone()).unwrap_or_default();
            http_reply(&mut s, "200 OK", body.as_bytes());
        }
        ("GET", "/cmd") => {
            let next = lock.lock().ok().and_then(|mut g| {
                g.last_poll = Some(Instant::now());
                (!g.queue.is_empty()).then(|| g.queue.remove(0))
            });
            cv.notify_all();
            let body = next.map_or_else(String::new, |(id, sh)| format!("#ID {id}\n{sh}"));
            http_reply(&mut s, "200 OK", body.as_bytes());
        }
        ("GET", p) if p.starts_with("/f/") => {
            let file = lock.lock().ok().and_then(|g| g.files.get(&p[3..]).cloned());
            match file.and_then(|f| std::fs::File::open(f).ok()) {
                Some(mut f) => {
                    let n = f.metadata().map(|m| m.len()).unwrap_or(0);
                    let _ = write!(
                        s,
                        "HTTP/1.0 200 OK\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = std::io::copy(&mut f, &mut s);
                }
                None => http_reply(&mut s, "404 Not Found", b""),
            }
        }
        ("POST", p) if p.starts_with("/out/") => {
            let mut body = Vec::new();
            let _ = (&mut r).take(len.min(64 << 20)).read_to_end(&mut body);
            if let Ok(mut g) = lock.lock() {
                g.outputs
                    .entry(p[5..].to_string())
                    .or_default()
                    .extend(body);
            }
            cv.notify_all();
            http_reply(&mut s, "200 OK", b"");
        }
        ("POST", "/click") | ("POST", "/keys") | ("POST", "/click-text") => {
            let mut body = Vec::new();
            let _ = (&mut r).take(len.min(4096)).read_to_end(&mut body);
            let body = String::from_utf8_lossy(&body).into_owned();
            let input = match path {
                "/click" => parse_click(&body).map(|(x, y)| HostInput::Click(x, y)),
                "/keys" => parse_keys(&body).map(HostInput::Keys),
                _ => (!ocr_words(&body).is_empty())
                    .then(|| HostInput::ClickText(body.trim().to_string())),
            };
            let Some(input) = input else {
                http_reply(&mut s, "400 Bad Request", b"x y | keys | text");
                return;
            };
            let Ok(mut g) = lock.lock() else { return };
            g.next_click += 1;
            let id = g.next_click;
            g.clicks.push((id, input));
            cv.notify_all();
            let end = Instant::now() + Duration::from_secs(60);
            while !g.clicked.contains_key(&id) && Instant::now() < end {
                g = match cv.wait_timeout(g, Duration::from_millis(500)) {
                    Ok(v) => v.0,
                    Err(_) => return,
                };
            }
            let done = g.clicked.remove(&id);
            let said = g.said.remove(&id).unwrap_or_default();
            drop(g);
            match done {
                Some(true) => http_reply(&mut s, "200 OK", said.as_bytes()),
                Some(false) => http_reply(&mut s, "500 Error", said.as_bytes()),
                None => http_reply(&mut s, "504 Timeout", b"nobody answered"),
            }
        }
        ("POST", p) if p.starts_with("/up/") && plain_file_name(&p[4..]) => {
            let dir = lock
                .lock()
                .map(|g| g.upload_dir.clone())
                .unwrap_or_default();
            let dest = dir.join(format!("up-{}", &p[4..]));
            let ok = std::fs::File::create(&dest)
                .and_then(|mut f| std::io::copy(&mut (&mut r).take(len.min(8 << 30)), &mut f))
                .is_ok();
            if ok {
                if let Ok(mut g) = lock.lock() {
                    g.uploads.insert(p[4..].to_string(), dest);
                }
            }
            cv.notify_all();
            http_reply(&mut s, if ok { "200 OK" } else { "500 Error" }, b"");
        }
        _ => http_reply(&mut s, "404 Not Found", b""),
    }
}

impl Channel {
    fn start(upload_dir: &Path) -> Result<Channel, String> {
        let l = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("channel: {e}"))?;
        let port = l.local_addr().map_err(|e| e.to_string())?.port();
        let st = Arc::new((
            Mutex::new(ChanState {
                agent: agent_script(port),
                upload_dir: upload_dir.to_path_buf(),
                ..Default::default()
            }),
            Condvar::new(),
        ));
        let st2 = st.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let st3 = st2.clone();
                std::thread::spawn(move || serve_one(c, &st3));
            }
        });
        Ok(Channel { port, st, next: 0 })
    }

    fn agent_seen(&self) -> bool {
        self.st.0.lock().is_ok_and(|g| g.last_poll.is_some())
    }

    /// The machine rebooted: the agent of the boot before is gone, a new
    /// one must call (commands never fetched are dropped with it).
    fn forget_agent(&self) {
        if let Ok(mut g) = self.st.0.lock() {
            g.last_poll = None;
            g.queue.clear();
            g.outputs.clear();
        }
    }

    fn offer(&self, name: &str, path: &Path) {
        if let Ok(mut g) = self.st.0.lock() {
            g.files.insert(name.to_string(), path.to_path_buf());
        }
    }

    /// Runs a shell script in the guest: its output and exit code.
    fn exec(&mut self, script: &str, timeout: Duration) -> Result<(String, i32), String> {
        self.exec_clicking(script, timeout, None)
    }

    /// [`Channel::exec`] that presses the guest's clicks (`POST /click`) on
    /// its screen through QMP while it waits.
    fn exec_clicking(
        &mut self,
        script: &str,
        timeout: Duration,
        mut q: Option<&mut Qmp>,
    ) -> Result<(String, i32), String> {
        self.next += 1;
        let id = format!("c{}", self.next);
        let (lock, cv) = &*self.st;
        lock.lock()
            .map_err(|_| "channel lock")?
            .queue
            .push((id.clone(), script.to_string()));
        let end = Instant::now() + timeout;
        let mut g = lock.lock().map_err(|_| "channel lock")?;
        loop {
            if !g.clicks.is_empty() {
                let todo: Vec<(u64, HostInput)> = std::mem::take(&mut g.clicks);
                let dir = g.upload_dir.clone();
                drop(g);
                let mut done = Vec::new();
                for (cid, input) in todo {
                    let r = match q.as_deref_mut() {
                        Some(q) => q.give(&input, &dir, cid),
                        None => Err("no screen to give input to".into()),
                    };
                    done.push((cid, r));
                }
                g = lock.lock().map_err(|_| "channel lock")?;
                for (cid, r) in done {
                    g.clicked.insert(cid, r.is_ok());
                    g.said.insert(cid, r.unwrap_or_else(|e| e));
                }
                cv.notify_all();
                continue;
            }
            if let Some(o) = g.outputs.get(&id) {
                let text = String::from_utf8_lossy(o).into_owned();
                if let Some(i) = text.rfind("__EXIT=") {
                    let code = text[i + 7..].trim().parse().unwrap_or(-1);
                    return Ok((text[..i].to_string(), code));
                }
            }
            let now = Instant::now();
            if now >= end {
                return Err(format!(
                    "the guest did not answer in {} s: {}",
                    timeout.as_secs(),
                    script.lines().next().unwrap_or("")
                ));
            }
            g = cv
                .wait_timeout(g, (end - now).min(Duration::from_millis(500)))
                .map_err(|_| "channel lock")?
                .0;
        }
    }

    fn upload(&self, name: &str) -> Option<PathBuf> {
        self.st.0.lock().ok()?.uploads.get(name).cloned()
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The run
// ─────────────────────────────────────────────────────────────────────────────

/// What the robot passes to a VM run.
pub struct VmRun<'a> {
    pub scenario: &'a Path,
    pub vm: &'a str,
    pub deliver: Option<&'a Deliver>,
    pub out: &'a Path,
    pub language: Option<&'a str>,
    /// `--window`: the application to deliver instead of `[stand.deliver]`.
    pub window: Option<&'a Path>,
    /// How long a busy machine is waited for.
    pub wait: Duration,
    pub update_golden: bool,
    /// The scenario's `reboot` steps: their numbers and timeouts. With any
    /// the disk is the run's own layer ([`RUN_DISK`]), not `-snapshot`.
    pub reboots: Vec<(usize, Duration)>,
    /// The guest robot runs as root (a real login, `login:` sessions).
    pub as_root: bool,
}

/// The folder of all machines.
pub fn vms_root() -> PathBuf {
    std::env::var_os("BRIGHELLA_VM_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into())).join("VMs")
        })
}

struct Log {
    lines: Vec<String>,
    file: Option<std::fs::File>,
    t0: Instant,
}

impl Log {
    fn line(&mut self, s: &str) {
        let l = format!("[{:7.1}s] vm: {s}", self.t0.elapsed().as_secs_f64());
        if let Some(f) = &mut self.file {
            let _ = writeln!(f, "{l}");
        }
        eprintln!("{l}");
        self.lines.push(l);
    }
}

/// Our qemu: quit over QMP, then waited for; killed by its PID (ours) if
/// it stays.
struct OwnQemu {
    child: Child,
    qmp: Option<Qmp>,
}

impl Drop for OwnQemu {
    fn drop(&mut self) {
        if let Some(q) = &mut self.qmp {
            let _ = q.cmd("quit", "{}");
        }
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn sha256_of(p: &Path) -> Result<String, String> {
    let o = Command::new("sha256sum")
        .arg(p)
        .output()
        .map_err(|e| format!("sha256sum: {e}"))?;
    let s = String::from_utf8_lossy(&o.stdout);
    s.split_whitespace()
        .next()
        .map(str::to_string)
        .filter(|h| h.len() == 64)
        .ok_or_else(|| format!("sha256sum {}: no sum", p.display()))
}

/// The ISO against its sum, remembered by size and time.
fn check_iso(dir: &Path, iso: &str, want: &str, log: &mut Log) -> Result<(), String> {
    let p = dir.join(iso);
    let md = std::fs::metadata(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let stamp = format!(
        "{} {} {}",
        md.len(),
        md.modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs()),
        want.to_lowercase()
    );
    let mark = dir.join(format!(".{iso}.sha256-ok"));
    if std::fs::read_to_string(&mark).is_ok_and(|s| s.trim() == stamp) {
        return Ok(());
    }
    log.line(&format!("checking the sha256 of {iso}"));
    let got = sha256_of(&p)?;
    if !got.eq_ignore_ascii_case(want) {
        return Err(format!(
            "{iso}: sha256 {got}, the description says {want}: the image is not the one described"
        ));
    }
    let _ = std::fs::write(&mark, stamp);
    Ok(())
}

fn flock_try(f: &std::fs::File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: flock on a descriptor we own.
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// Takes the machine: the lock and no foreign qemu, waiting up to `wait`
/// (looking once a minute). `Err((skip, why))`: `skip` — busy or absent.
fn take_machine(
    dir: &Path,
    files: &[PathBuf],
    wait: Duration,
    log: &mut Log,
) -> Result<std::fs::File, (bool, String)> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK_FILE))
        .map_err(|e| (false, format!("{}: {e}", dir.join(LOCK_FILE).display())))?;
    let end = Instant::now() + wait;
    loop {
        let mut why = None;
        if !flock_try(&lock) {
            why = Some("another robot run holds the machine (brighella.lock)".to_string());
        } else {
            let foreign = foreign_qemu(dir, files);
            if foreign.is_empty() {
                return Ok(lock);
            }
            // Not ours: let it go and look again later.
            // SAFETY: unlocking our own descriptor.
            unsafe {
                use std::os::fd::AsRawFd;
                libc::flock(lock.as_raw_fd(), libc::LOCK_UN);
            }
            why = why.or(Some(format!(
                "the machine is in use by another qemu (pid {}): it is left alone",
                foreign
                    .iter()
                    .map(|(p, _)| p.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        let why = why.unwrap_or_default();
        let now = Instant::now();
        if now >= end {
            return Err((true, why));
        }
        log.line(&format!(
            "{why}; waiting (up to {} s more)",
            (end - now).as_secs()
        ));
        std::thread::sleep((end - now).min(Duration::from_secs(60)));
    }
}

/// Runs the scenario in the machine. `Ok((report, code))` as a scenario
/// run; `Err` — the stand could not be set up (exit code 1).
pub fn run(r: &VmRun) -> Result<(String, i32), String> {
    let mut log = Log {
        lines: Vec::new(),
        file: std::fs::File::create(r.out.join("vm.txt")).ok(),
        t0: Instant::now(),
    };
    let skipped = |why: String, log: &Log| -> Result<(String, i32), String> {
        let mut rep = format!(
            "VM stand \"{}\" — scenario {}\nSKIPPED: {why}\n",
            r.vm,
            r.scenario.display()
        );
        for l in &log.lines {
            let _ = writeln!(rep, "{l}");
        }
        Ok((rep, crate::scenario::SKIPPED_CODE))
    };
    let dir = vms_root().join(r.vm);
    let spec_path = dir.join(SPEC_FILE);
    let Ok(text) = std::fs::read_to_string(&spec_path) else {
        return skipped(
            format!(
                "no machine \"{}\" here ({} is missing)",
                r.vm,
                spec_path.display()
            ),
            &log,
        );
    };
    let spec = parse_spec(&text).map_err(|e| format!("{}: {e}", spec_path.display()))?;
    log.line(&format!(
        "machine \"{}\": {} ({})",
        r.vm,
        spec.name,
        dir.display()
    ));
    if !Path::new("/dev/kvm").exists() {
        return skipped("no /dev/kvm on this machine".into(), &log);
    }
    let Some(_qemu) = std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join("qemu-system-x86_64"))
            .find(|p| p.is_file())
    }) else {
        return skipped("qemu-system-x86_64 not found".into(), &log);
    };
    let files: Vec<PathBuf> = [&spec.iso, &spec.disk, &spec.kernel, &spec.initrd]
        .into_iter()
        .flatten()
        .map(|f| dir.join(f))
        .collect();
    for f in &files {
        if !f.is_file() {
            return skipped(format!("{} is missing", f.display()), &log);
        }
    }

    // What goes into the guest — known before the machine is taken.
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let app_file: Option<(PathBuf, bool)> = match (r.window, r.deliver) {
        (Some(w), _) => Some((w.to_path_buf(), is_package_file(w))),
        (None, Some(d)) => match (&d.appimage, &d.package) {
            (Some(a), _) => Some((newest_match(a, &home)?, false)),
            (None, Some(p)) => Some((newest_match(p, &home)?, true)),
            _ => None,
        },
        (None, None) => None,
    };
    let Some((app_file, is_package)) = app_file else {
        return Err("a VM scenario needs [stand.deliver] appimage/package or --window".into());
    };
    let app_name = app_file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !plain_file_name(&app_name) {
        return Err(format!(
            "{}: the file name must be plain (letters, digits, - _ . +)",
            app_file.display()
        ));
    }
    let robot = match &spec.guest_robot {
        Some(g) => dir.join(g),
        None => std::env::current_exe().map_err(|e| format!("the robot binary: {e}"))?,
    };
    log.line(&format!(
        "delivers {} ({}), robot {}",
        app_file.display(),
        if is_package { "package" } else { "AppImage" },
        robot.display()
    ));

    if !r.reboots.is_empty() && spec.disk.is_none() {
        return Err(format!(
            "the scenario reboots the machine, but \"{}\" has no disk (a live session forgets everything at a reboot)",
            r.vm
        ));
    }
    let mut m = match launch(
        r.vm,
        &dir,
        &spec,
        &files,
        r.wait,
        !r.reboots.is_empty(),
        &mut log,
    )? {
        Launch::Up(m) => m,
        Launch::Skip(why) => return skipped(why, &log),
    };
    // Every boot's guest report, and after which step it rebooted.
    let mut boots: Vec<(String, usize)> = Vec::new();
    let result = bring_up(&spec, &dir, r.out, &mut m, &mut log).and_then(|()| {
        let mut resume = None;
        loop {
            let (rep, code) = drive(
                r,
                &spec,
                &m.run_dir,
                &mut m.chan,
                m.vm.qmp.as_mut(),
                &mut log,
                &robot,
                &app_file,
                &app_name,
                is_package,
                m.pkg.as_ref(),
                resume,
            )?;
            if code != crate::scenario::REBOOT_CODE {
                break Ok((rep, code));
            }
            let mark_file = r.out.join(crate::scenario::REBOOT_MARK_FILE);
            let mark = std::fs::read_to_string(&mark_file).ok();
            let _ = std::fs::remove_file(&mark_file);
            let (n, timeout) = reboot_step(mark.as_deref(), &r.reboots, resume)?;
            for e in keep_boot_files(r.out, boots.len() + 1) {
                log.line(&format!("boot {}: not kept apart: {e}", boots.len() + 1));
            }
            boots.push((rep, n));
            log.line(&format!(
                "boot {}: the guest robot stopped at the reboot step {n} (boot{}-report.txt)",
                boots.len(),
                boots.len()
            ));
            reboot(&spec, &dir, r.out, &mut m, &mut log, n, timeout)?;
            resume = Some(n);
        }
    });
    // The last look before the machine goes down.
    if let Some(q) = &mut m.vm.qmp {
        let f = r.out.join("vm-final.png");
        match q.screendump(&f) {
            Ok(()) => log.line("last screen: vm-final.png"),
            Err(e) => log.line(&format!("last screen: {e}")),
        }
    }
    drop(m);
    // The layer holds what the guest wrote (a whole image after a rebase).
    let _ = std::fs::remove_file(dir.join(RUN_DIR).join(RUN_DISK));
    log.line("the machine is down");
    let (guest_report, code) = match result {
        Ok((last, code)) => (boots_report(&boots, &last), code),
        Err(e) => {
            log.line(&format!("FAILED: {e}"));
            let mut rep = format!(
                "VM stand \"{}\" ({}) — scenario {}\nthe stand could not be set up: {e}\n",
                r.vm,
                spec.name,
                r.scenario.display()
            );
            for l in &log.lines {
                let _ = writeln!(rep, "{l}");
            }
            if !boots.is_empty() {
                rep.push('\n');
                rep.push_str(&boots_report(
                    &boots,
                    "(the robot did not run in this boot)\n",
                ));
            }
            return Ok((rep, 1));
        }
    };
    let mut rep = format!(
        "VM stand \"{}\": {} — the robot ran inside the machine (--vm-guest)\n",
        r.vm, spec.name
    );
    for l in &log.lines {
        let _ = writeln!(rep, "{l}");
    }
    rep.push('\n');
    rep.push_str(&guest_report);
    Ok((rep, code))
}

/// A machine the robot booted: its qemu, the channel, the lock.
struct Booted {
    run_dir: PathBuf,
    // Field order: the qemu goes down before the lock is let go.
    vm: OwnQemu,
    chan: Channel,
    /// The host's package cache, while the guest can reach it.
    pkg: Option<crate::pkg_cache::Ready>,
    /// After a reboot the agent comes back by itself (an autostart entry):
    /// it is waited for before the terminal keys are tried.
    agent_returns: bool,
    _lock: std::fs::File,
}

enum Launch {
    Up(Box<Booted>),
    Skip(String),
}

/// Takes the machine and starts our qemu on it (up to its QMP).
#[allow(clippy::too_many_arguments)]
fn launch(
    name: &str,
    dir: &Path,
    spec: &VmSpec,
    files: &[PathBuf],
    wait: Duration,
    layer: bool,
    log: &mut Log,
) -> Result<Launch, String> {
    let qemu = std::env::var_os("PATH")
        .and_then(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join("qemu-system-x86_64"))
                .find(|p| p.is_file())
        })
        .ok_or("qemu-system-x86_64 not found")?;
    let lock = match take_machine(dir, files, wait, log) {
        Ok(l) => l,
        Err((true, why)) => return Ok(Launch::Skip(why)),
        Err((false, why)) => return Err(why),
    };
    if let (Some(iso), Some(sum)) = (&spec.iso, &spec.iso_sha256) {
        check_iso(dir, iso, sum, log)?;
    }
    // The package cache: up before the machine (an image to build, the
    // seed to hand over); a cache that cannot come up is said and skipped.
    let host_caches = match crate::pkg_cache::read_host_config(&vms_root()) {
        Ok(c) => c,
        Err(e) => {
            log.line(&format!("cache: NOT USED: {e}"));
            Vec::new()
        }
    };
    // The apt cache: the one kind there is so far.
    let cache = match host_caches.first() {
        Some(c) => {
            let mut said = Vec::new();
            let got = crate::pkg_cache::ensure(c, &vms_root(), &mut |l| said.push(l));
            for l in said {
                log.line(&l);
            }
            match got {
                Ok(ready) => {
                    log.line(&format!(
                        "cache: {} on 127.0.0.1:{}, seed: {}",
                        c.kind.name(),
                        c.port,
                        if ready.seeds.is_empty() {
                            "none".to_string()
                        } else {
                            ready
                                .seeds
                                .iter()
                                .map(|p| p.display().to_string())
                                .collect::<Vec<_>>()
                                .join(", ")
                        }
                    ));
                    Some(ready)
                }
                Err(e) => {
                    log.line(&format!(
                        "cache: NOT USED, the guest downloads directly: {e}"
                    ));
                    None
                }
            }
        }
        None => None,
    };
    let run_dir = dir.join(RUN_DIR);
    let _ = std::fs::remove_dir_all(&run_dir);
    std::fs::create_dir_all(&run_dir).map_err(|e| format!("{}: {e}", run_dir.display()))?;

    let chan = Channel::start(&run_dir)?;
    log.line(&format!(
        "channel on 127.0.0.1:{} (10.0.2.2 in the guest)",
        chan.port
    ));
    if spec.uefi {
        let src = prepare_uefi_vars(dir, &run_dir, ovmf_code().as_deref())?;
        log.line(&format!("UEFI: variables from {}", src.display()));
    }
    let layer = layer && spec.disk.is_some();
    if let (true, Some(d)) = (layer, &spec.disk) {
        let st = Command::new("qemu-img")
            .args(layer_args(dir, &run_dir, d))
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("qemu-img: {e}"))?;
        if !st.status.success() {
            return Err(format!(
                "qemu-img create (the run's layer over {d}): {}",
                String::from_utf8_lossy(&st.stderr).trim()
            ));
        }
        log.line(&format!(
            "disk: {d} under the run's own layer {RUN_DISK} (the scenario reboots; the disk is not written)"
        ));
    }
    let args = qemu_args_with(spec, dir, &run_dir, name, layer);
    let qlog = std::fs::File::create(run_dir.join("qemu.log")).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(&qemu);
    cmd.args(&args)
        .current_dir(&run_dir)
        .stdin(Stdio::null())
        .stdout(qlog.try_clone().map_err(|e| e.to_string())?)
        .stderr(qlog);
    // SAFETY: only prctl between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let child = cmd.spawn().map_err(|e| format!("qemu: {e}"))?;
    log.line(&format!(
        "qemu started (pid {}): {}",
        child.id(),
        args.join(" ")
    ));
    let mut vm = OwnQemu { child, qmp: None };
    let sock = run_dir.join("qmp.sock");
    let start = Instant::now();
    while vm.qmp.is_none() {
        if let Ok(Some(st)) = vm.child.try_wait() {
            let tail = std::fs::read_to_string(run_dir.join("qemu.log")).unwrap_or_default();
            return Err(format!("qemu ended at once ({st}): {}", tail.trim()));
        }
        if start.elapsed() > Duration::from_secs(30) {
            return Err("qemu: no QMP socket in 30 s".into());
        }
        if sock.exists() {
            vm.qmp = Qmp::connect(&sock, spec.resolution).ok();
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Ok(Launch::Up(Box::new(Booted {
        run_dir,
        vm,
        chan,
        pkg: cache,
        agent_returns: false,
        _lock: lock,
    })))
}

/// One command file of the console (`NNN.sh`): its directives — files
/// offered to the guest (`#OFFER name=/host/path`), screenshots taken by
/// the host after the script (`#SHOT name.png`), keys pressed by the host
/// before it (`#KEYS ctrl+alt+f3`) — and the script.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ConsoleCmd {
    pub offers: Vec<(String, PathBuf)>,
    pub shots: Vec<String>,
    pub keys: Vec<String>,
    pub timeout_s: Option<u64>,
}

pub fn console_cmd(text: &str) -> Result<ConsoleCmd, String> {
    let mut c = ConsoleCmd::default();
    for l in text.lines() {
        if let Some(v) = l.strip_prefix("#OFFER ") {
            let (n, p) = v.split_once('=').ok_or("#OFFER name=/path")?;
            if !plain_file_name(n.trim()) || !p.trim().starts_with('/') {
                return Err(format!("#OFFER {v}: a plain name and an absolute path"));
            }
            c.offers.push((n.trim().into(), PathBuf::from(p.trim())));
        } else if let Some(v) = l.strip_prefix("#SHOT ") {
            if !plain_file_name(v.trim()) || !v.trim().ends_with(".png") {
                return Err(format!("#SHOT {v}: a plain .png name"));
            }
            c.shots.push(v.trim().into());
        } else if let Some(v) = l.strip_prefix("#KEYS ") {
            qcodes(v.trim()).ok_or_else(|| format!("#KEYS {v}: unknown keys"))?;
            c.keys.push(v.trim().into());
        } else if let Some(v) = l.strip_prefix("#TIMEOUT ") {
            c.timeout_s = Some(v.trim().parse().map_err(|_| "#TIMEOUT seconds")?);
        }
    }
    Ok(c)
}

/// `--vm-console NAME`: boots the machine as for a scenario (agent,
/// `cache`, `setup`) and runs the shell scripts that appear in
/// `<out>/cmd/` (`NNN.sh`, in name order; `#OFFER`/`#SHOT`/`#KEYS`
/// directives, see [`console_cmd`]) in the guest, the output into
/// `NNN.out` (`__EXIT=<code>` last), files the guest posted to
/// `$BRIGHELLA_CHANNEL/up/<name>` into `<out>/up/`. Ends when `<out>/stop`
/// appears (or after `hours`). For looking around in a guest and for steps
/// the robot does not know yet; the machine is the robot's as in a run.
pub fn console(name: &str, out: &Path, wait: Duration, hours: u64) -> Result<i32, String> {
    check_vm_name(name)?;
    std::fs::create_dir_all(out.join("cmd")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(out.join("up")).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(out.join("stop"));
    let mut log = Log {
        lines: Vec::new(),
        file: std::fs::File::create(out.join("vm.txt")).ok(),
        t0: Instant::now(),
    };
    let dir = vms_root().join(name);
    let spec_path = dir.join(SPEC_FILE);
    let text =
        std::fs::read_to_string(&spec_path).map_err(|e| format!("{}: {e}", spec_path.display()))?;
    let spec = parse_spec(&text).map_err(|e| format!("{}: {e}", spec_path.display()))?;
    let files: Vec<PathBuf> = [&spec.iso, &spec.disk, &spec.kernel, &spec.initrd]
        .into_iter()
        .flatten()
        .map(|f| dir.join(f))
        .collect();
    let mut m = match launch(name, &dir, &spec, &files, wait, false, &mut log)? {
        Launch::Up(m) => m,
        Launch::Skip(why) => {
            log.line(&format!("SKIPPED: {why}"));
            return Ok(crate::scenario::SKIPPED_CODE);
        }
    };
    bring_up(&spec, &dir, out, &mut m, &mut log)?;
    let _ = std::fs::write(out.join("ready"), "");
    log.line(&format!(
        "console ready: scripts in {}",
        out.join("cmd").display()
    ));
    let end = Instant::now() + Duration::from_secs(hours * 3600);
    let mut done: std::collections::BTreeSet<String> = Default::default();
    while Instant::now() < end && !out.join("stop").exists() {
        let mut names: Vec<String> = std::fs::read_dir(out.join("cmd"))
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.ends_with(".sh"))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        let Some(n) = names.into_iter().find(|n| !done.contains(n)) else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        done.insert(n.clone());
        let script = std::fs::read_to_string(out.join("cmd").join(&n)).unwrap_or_default();
        let outf = out.join("cmd").join(n.replace(".sh", ".out"));
        let c = match console_cmd(&script) {
            Ok(c) => c,
            Err(e) => {
                let _ = std::fs::write(&outf, format!("{e}\n__EXIT=2\n"));
                continue;
            }
        };
        for (fname, path) in &c.offers {
            m.chan.offer(fname, path);
        }
        if let Some(q) = &mut m.vm.qmp {
            for k in &c.keys {
                if let Some(keys) = qcodes(k) {
                    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
                    let _ = q.keys(&refs);
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        }
        let full = format!(
            "export BRIGHELLA_CHANNEL=http://10.0.2.2:{}\n{script}",
            m.chan.port
        );
        log.line(&format!("console: {n}"));
        let res = m
            .chan
            .exec(&full, Duration::from_secs(c.timeout_s.unwrap_or(1800)));
        let text = match res {
            Ok((o, code)) => format!("{o}__EXIT={code}\n"),
            Err(e) => format!("{e}\n__EXIT=-1\n"),
        };
        for sh in &c.shots {
            if let Some(q) = &mut m.vm.qmp {
                let _ = q.screendump(&out.join(sh));
            }
        }
        // Files the guest posted: into <out>/up/.
        if let Ok(g) = m.chan.st.0.lock() {
            for (k, v) in &g.uploads {
                let _ = std::fs::copy(v, out.join("up").join(k));
            }
        }
        let _ = std::fs::write(&outf, text);
    }
    if let Some(q) = &mut m.vm.qmp {
        let _ = q.screendump(&out.join("vm-final.png"));
    }
    drop(m);
    log.line("the machine is down");
    Ok(0)
}

/// Waits for a still graphical screen.
fn wait_desktop(
    spec: &VmSpec,
    run_dir: &Path,
    q: &mut Qmp,
    log: &mut Log,
    deadline: Instant,
) -> Result<(), String> {
    let settle = Instant::now() + Duration::from_secs(spec.settle_seconds);
    while Instant::now() < settle {
        std::thread::sleep(Duration::from_secs(2));
    }
    let mut prev: Option<Vec<u8>> = None;
    let mut still = 0;
    let shot = run_dir.join("boot.png");
    let mut no_surface_said = false;
    while Instant::now() < deadline {
        // A GL device has no surface until the guest sets a mode.
        if let Err(e) = q.screendump(&shot) {
            if !e.contains("no surface") {
                return Err(e);
            }
            if !no_surface_said {
                log.line("no screen surface yet (the guest has not set a mode)");
                no_surface_said = true;
            }
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        std::thread::sleep(Duration::from_millis(500));
        if let Ok(img) = crate::visual_compare::load(&shot) {
            let (sig, colours) = screen_signature(&img);
            if (colours >= 256 || spec.console)
                && prev.as_ref().is_some_and(|p| same_screen(p, &sig))
            {
                still += 1;
                if still >= 2 {
                    log.line(&format!("a still desktop ({colours}+ colours)"));
                    return Ok(());
                }
            } else {
                still = 0;
            }
            prev = Some(sig);
        }
        std::thread::sleep(Duration::from_secs(5));
    }
    // A GL device whose screen QMP never gives (egl-headless): the session
    // is looked for blind — the terminal keys and the agent tell.
    if no_surface_said && prev.is_none() {
        log.line(&format!(
            "no screen surface in {} s: QMP gives no picture of this GPU; going on blind",
            spec.boot_seconds
        ));
        return Ok(());
    }
    Err(format!(
        "no still desktop in {} s (boot.png)",
        spec.boot_seconds
    ))
}

/// How long one `setup` command or the installation may take: with a
/// package cache a slow first download is paid once, room for it.
fn command_time(cache: Option<&crate::pkg_cache::Ready>) -> Duration {
    Duration::from_secs(if cache.is_some() { 3 * 3600 } else { 2400 })
}

/// How many packages the guest's `apt-get` took from the seed so far.
fn seed_count(chan: &mut Channel) -> usize {
    chan.exec(
        "cat /tmp/brighella-seed.log 2>/dev/null | wc -l",
        Duration::from_secs(30),
    )
    .ok()
    .and_then(|(o, _)| o.trim().parse().ok())
    .unwrap_or(0)
}

/// The desktop, the agent, the machine's packages (`debs`), the host's
/// package cache, the kept folders ([`VmSpec::cache`]), `setup` (its
/// output also into `out`). A package cache the guest cannot reach is let go.
fn bring_up(
    spec: &VmSpec,
    dir: &Path,
    out: &Path,
    m: &mut Booted,
    log: &mut Log,
) -> Result<(), String> {
    let run_dir = m.run_dir.clone();
    let chan = &mut m.chan;
    let deadline = Instant::now() + Duration::from_secs(spec.boot_seconds);
    let q = m.vm.qmp.as_mut().ok_or("no QMP")?;
    wait_desktop(spec, &run_dir, q, log, deadline)?;
    // The agent: a terminal, one typed line; again while the boot time lasts
    // (at least two minutes more: a blind boot used all of it).
    let deadline = deadline.max(Instant::now() + Duration::from_secs(120));
    if m.agent_returns {
        let by_itself = Instant::now() + Duration::from_secs(180);
        while !chan.agent_seen() && Instant::now() < by_itself.min(deadline) {
            std::thread::sleep(Duration::from_millis(500));
        }
        if chan.agent_seen() {
            log.line("the agent came back by itself (autostart)");
        } else {
            log.line("the agent did not come back by itself in 180 s: the terminal keys");
        }
    }
    let mut tries = 0;
    while !chan.agent_seen() {
        if Instant::now() >= deadline || tries >= 5 {
            let _ = q.screendump(&run_dir.join("bootstrap-failed.png"));
            return Err("the guest agent never called the channel (bootstrap-failed.png)".into());
        }
        tries += 1;
        if tries > 1 {
            q.keys(&["esc"])?;
            std::thread::sleep(Duration::from_secs(1));
        }
        for combo in &spec.terminal {
            let keys = qcodes(combo).ok_or("terminal keys")?;
            let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
            q.keys(&refs)?;
            std::thread::sleep(Duration::from_millis(300));
        }
        std::thread::sleep(Duration::from_secs(4 + 2 * tries));
        let line = match &spec.console_user {
            Some(u) => {
                let f = run_dir.join("console-user.sh");
                std::fs::write(&f, console_user_script(chan.port, u)).map_err(|e| e.to_string())?;
                chan.offer("console-user.sh", &f);
                console_user_line(chan.port)
            }
            None => bootstrap_line(chan.port),
        };
        q.type_text(&line)?;
        q.keys(&["ret"])?;
        log.line(&format!(
            "terminal opened and the agent line typed (try {tries})"
        ));
        let end = Instant::now() + Duration::from_secs(25);
        while !chan.agent_seen() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    log.line("the guest agent is there");
    let (info, _) = chan.exec(
        ". /etc/os-release; echo \"$PRETTY_NAME\"; uname -r; echo \"user $(id -un) DISPLAY=$DISPLAY $XDG_SESSION_TYPE $XDG_CURRENT_DESKTOP\"",
        Duration::from_secs(30),
    )?;
    for l in info.lines() {
        log.line(&format!("guest: {l}"));
    }
    if let Some(d) = &spec.debs {
        let dir = dir.join(d);
        let mut names: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map_err(|e| format!("debs {}: {e}", dir.display()))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "deb" || x == "rpm"))
            .collect();
        names.sort();
        let mut fetch =
            format!("set -e; mkdir -p \"$HOME/{GUEST_DIR}/debs\"; cd \"$HOME/{GUEST_DIR}/debs\"\n");
        for p in &names {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !plain_file_name(&name) {
                return Err(format!(
                    "debs: {}: the file name must be plain",
                    p.display()
                ));
            }
            chan.offer(&name, p);
            let _ = writeln!(
                fetch,
                "curl -sf -o {name} http://10.0.2.2:{}/f/{name}; echo '{}  {name}' | sha256sum -c --quiet",
                chan.port,
                sha256_of(p)?
            );
        }
        let (o, code) = chan.exec(&fetch, Duration::from_secs(900))?;
        if code != 0 {
            return Err(format!("debs delivery failed ({code}): {}", o.trim()));
        }
        log.line(&format!(
            "{} package(s) of {d}/ brought into ~/{GUEST_DIR}/debs (sha256 checked)",
            names.len()
        ));
    }
    if let Some(c) = &m.pkg {
        let (o, _) = chan.exec(
            &crate::pkg_cache::guest_script(&c.cfg, c.seeds.len()),
            Duration::from_secs(60),
        )?;
        if o.contains("cache: on") {
            log.line(&format!(
                "cache: the guest's {} goes through 10.0.2.2:{}",
                c.cfg.kind.name(),
                c.cfg.port
            ));
        } else {
            log.line(&format!(
                "cache: NOT USED, the guest cannot reach it: {}",
                o.trim()
            ));
            m.pkg = None;
        }
    }
    let cache = m.pkg.as_ref();
    let command_time = command_time(cache);
    let mut missing = Vec::new();
    for c in &spec.cache {
        let rel = cache_file(c).ok_or_else(|| format!("cache: {c}: an absolute plain path"))?;
        let f = dir.join(&rel);
        if !f.is_file() {
            missing.push((c.clone(), rel));
            continue;
        }
        let name = format!("cache-{}", rel.trim_start_matches("cache/"));
        chan.offer(&name, &f);
        let sum = sha256_of(&f)?;
        let (o, code) = chan.exec(
            &format!(
                "set -e; {AS_ROOT} curl -sf -o /tmp/{name} http://10.0.2.2:{}/f/{name}; echo '{sum}  /tmp/{name}' | sha256sum -c --quiet; s tar -xzf /tmp/{name} -C /; s rm -f /tmp/{name}",
                chan.port
            ),
            Duration::from_secs(900),
        )?;
        if code != 0 {
            return Err(format!("cache {c}: not unpacked ({code}): {}", o.trim()));
        }
        log.line(&format!("cache {c}: unpacked from {rel}"));
    }
    let mut setup_log = String::new();
    for s in &spec.setup {
        log.line(&format!("setup: {s}"));
        let (o, code) = chan.exec(s, command_time)?;
        setup_log.push_str(&format!("$ {s}\n{o}\n"));
        let _ = std::fs::write(run_dir.join("setup.log"), &setup_log);
        let _ = std::fs::write(out.join("vm-setup.log"), &setup_log);
        if code != 0 {
            return Err(format!(
                "setup failed ({code}): {s}: {}",
                o.lines().rev().take(5).collect::<Vec<_>>().join(" | ")
            ));
        }
        if cache.is_some_and(|c| !c.seeds.is_empty()) {
            log.line(&format!(
                "cache: {} package(s) taken from the seed so far",
                seed_count(chan)
            ));
        }
    }
    for (c, rel) in missing {
        let name = rel.trim_start_matches("cache/").to_string();
        let (o, code) = chan.exec(
            &format!(
                "set -e; {AS_ROOT} s tar -czf /tmp/{name} -C / {}; curl -sf --data-binary @/tmp/{name} http://10.0.2.2:{}/up/{name}; s rm -f /tmp/{name}",
                shell_quote(c.trim_start_matches('/')),
                chan.port
            ),
            Duration::from_secs(900),
        )?;
        match chan.upload(&name).filter(|_| code == 0) {
            Some(up) => {
                let dest = dir.join(&rel);
                let _ = std::fs::create_dir_all(dest.parent().unwrap_or(dir));
                std::fs::rename(&up, &dest).map_err(|e| format!("{}: {e}", dest.display()))?;
                log.line(&format!("cache {c}: kept in {rel} for the next boots"));
            }
            None => log.line(&format!("cache {c}: not kept ({code}): {}", o.trim())),
        }
    }
    Ok(())
}

/// The guest's XDG autostart entry that brings the agent back after a
/// reboot (under the guest HOME).
pub const AGENT_AUTOSTART: &str = ".config/autostart/brighella-agent.desktop";

/// The guest script, written before a reboot, that makes the agent come
/// back by itself at the next login: an XDG autostart entry (Plasma, GNOME,
/// Cinnamon, Xfce… start it in the session, with its display and buses)
/// running `~/brighella/agent-again.sh`, which fetches the agent from the
/// channel as the typed line does — the network may come up a little later
/// than the session. The desktop after the reboot may be another one (an
/// image switched from KDE to GNOME), whose terminal keys the machine's
/// description does not know; those keys stay the fallback.
pub fn agent_autostart_script(port: u16) -> String {
    format!(
        // pre-review: allow shell-quote — GUEST_DIR is the constant "brighella", already inside "…"
        "set -e; mkdir -p \"$HOME/{GUEST_DIR}\" \"$HOME/.config/autostart\"\n\
         cat > \"$HOME/{GUEST_DIR}/agent-again.sh\" <<'BRIGHELLA_EOF'\n\
         #!/bin/bash\n\
         for i in $(seq 90); do a=$(curl -sf --max-time 5 http://10.0.2.2:{port}/a) && break; sleep 2; done\n\
         [ -n \"$a\" ] && setsid bash -c \"$a\" >/dev/null 2>&1 < /dev/null &\n\
         BRIGHELLA_EOF\n\
         chmod +x \"$HOME/{GUEST_DIR}/agent-again.sh\"\n\
         printf '[Desktop Entry]\\nType=Application\\nName=Brighella agent\\nExec=/bin/bash %s/{GUEST_DIR}/agent-again.sh\\nNoDisplay=true\\nX-GNOME-Autostart-enabled=true\\nX-KDE-autostart-phase=2\\n' \"$HOME\" > \"$HOME/{AGENT_AUTOSTART}\"\n\
         echo autostart ready\n"
    )
}

/// The guest's boot id (`/proc/sys/kernel/random/boot_id`): a new one
/// proves the machine booted again.
fn boot_id(chan: &mut Channel) -> Result<String, String> {
    let (o, code) = chan.exec(
        "cat /proc/sys/kernel/random/boot_id",
        Duration::from_secs(30),
    )?;
    let id = o.trim().to_string();
    if code != 0 || id.len() < 32 {
        return Err(format!("the guest's boot id: {}", o.trim()));
    }
    Ok(id)
}

/// Whether the events QMP read say the guest restarted: a guest reboot is a
/// `RESET` (qemu keeps running: no `-no-reboot`).
pub fn guest_restarted(events: &[String]) -> bool {
    events.iter().any(|e| e == "RESET")
}

/// The `reboot` step's host side: the agent is made to come back by itself
/// ([`agent_autostart_script`]), the guest is asked for `systemctl reboot`;
/// once QMP says it reset (within `timeout`, else a hard `system_reset`)
/// the desktop is waited for again ([`bring_up`]: the agent, `setup`) and
/// a new boot id is required. Returns the boot ids before and after.
fn reboot(
    spec: &VmSpec,
    dir: &Path,
    out: &Path,
    m: &mut Booted,
    log: &mut Log,
    step: usize,
    timeout: Duration,
) -> Result<(String, String), String> {
    let before = boot_id(&mut m.chan)?;
    let (o, code) = m.chan.exec(
        &agent_autostart_script(m.chan.port),
        Duration::from_secs(60),
    )?;
    if code != 0 {
        log.line(&format!(
            "reboot: the agent's autostart entry was not written ({code}): {}; the terminal keys bring it back",
            o.trim()
        ));
    }
    {
        let q = m.vm.qmp.as_mut().ok_or("no QMP")?;
        q.take_events()?;
    }
    // Answered at once; the reboot starts two seconds later. The session's user
    // may reboot through logind (polkit allows the active session); sudo else.
    let (o, code) = m.chan.exec(
        &format!(
            // pre-review: allow shell-quote — AS_ROOT defines the shell function s, no path
            "{AS_ROOT} (sleep 2; systemctl reboot || s systemctl reboot) >/dev/null 2>&1 < /dev/null & echo asked"
        ),
        Duration::from_secs(60),
    )?;
    let q = m.vm.qmp.as_mut().ok_or("no QMP")?;
    if code != 0 || !o.contains("asked") {
        log.line(&format!(
            "reboot after step {step}: the guest refused systemctl reboot ({code}): {}; a hard reset",
            o.trim()
        ));
        q.cmd("system_reset", "{}")?;
    } else {
        log.line(&format!(
            "reboot after step {step}: the guest runs systemctl reboot (boot {before}); waiting up to {} s for it to restart",
            timeout.as_secs()
        ));
    }
    let end = Instant::now() + timeout;
    let mut reset = false;
    while Instant::now() < end {
        if let Ok(Some(st)) = m.vm.child.try_wait() {
            return Err(format!(
                "qemu ended during the reboot ({st}): the machine powered off instead of restarting"
            ));
        }
        if guest_restarted(&q.take_events()?) {
            reset = true;
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    if reset {
        log.line("the guest restarted (QMP RESET)");
    } else {
        let shot = m.run_dir.join("reboot-stuck.png");
        let kept = q.screendump(&shot).and_then(|()| {
            std::fs::copy(&shot, out.join(format!("reboot-{step:02}-stuck.png")))
                .map_err(|e| e.to_string())
        });
        if let Err(e) = kept {
            log.line(&format!("the stuck screen was not kept: {e}"));
        }
        log.line(&format!(
            "the guest did not restart in {} s (reboot-{step:02}-stuck.png): a hard reset (system_reset)",
            timeout.as_secs()
        ));
        q.cmd("system_reset", "{}")?;
    }
    m.chan.forget_agent();
    m.agent_returns = true;
    let up = bring_up(spec, dir, out, m, log);
    m.agent_returns = false;
    up.map_err(|e| format!("after the reboot at step {step}: {e}"))?;
    let after = boot_id(&mut m.chan)?;
    if after == before {
        return Err(format!(
            "after the reboot at step {step} the guest has the same boot id {before}: it did not boot again"
        ));
    }
    // One agent per session: the entry is written again before the next reboot.
    let _ = m.chan.exec(
        &format!("rm -f \"$HOME/{AGENT_AUTOSTART}\""),
        Duration::from_secs(30),
    );
    log.line(&format!("the machine booted again (boot {after})"));
    Ok((before, after))
}

/// The guest reports of a run that rebooted, one after another under a
/// heading per boot; with no reboot the report as it is.
pub fn boots_report(boots: &[(String, usize)], last: &str) -> String {
    if boots.is_empty() {
        return last.to_string();
    }
    let mut out = String::new();
    for (i, (rep, n)) in boots.iter().enumerate() {
        let _ = writeln!(
            out,
            "======== boot {} (until the reboot after step {n}; boot{}-report.txt) ========",
            i + 1,
            i + 1
        );
        out.push_str(rep);
        out.push('\n');
    }
    let (_, n) = boots[boots.len() - 1];
    let _ = writeln!(
        out,
        "======== boot {} (after the reboot at step {n}) ========",
        boots.len() + 1
    );
    out.push_str(last);
    out
}

/// The files of one boot's guest output renamed before the next boot's
/// output comes into the same folder: `report.txt` → `boot1-report.txt`…
pub const BOOT_FILES: [&str; 5] = [
    "report.txt",
    "journal.txt",
    "guest-robot.txt",
    "vm-setup.log",
    "collected",
];

/// Renames one boot's files ([`BOOT_FILES`]) to `boot<N>-…`; the files that
/// could not be renamed, with why (the next boot's output overwrites them).
fn keep_boot_files(out: &Path, boot: usize) -> Vec<String> {
    let mut failed = Vec::new();
    for f in BOOT_FILES {
        let from = out.join(f);
        if from.exists() {
            if let Err(e) = std::fs::rename(&from, out.join(format!("boot{boot}-{f}"))) {
                failed.push(format!("{f}: {e}"));
            }
        }
    }
    failed
}

/// The step a guest robot that ended with [`crate::scenario::REBOOT_CODE`]
/// reboots after (its [`crate::scenario::REBOOT_MARK_FILE`]), checked: one
/// of the scenario's `reboot` steps, past the step it resumed from.
pub fn reboot_step(
    mark: Option<&str>,
    reboots: &[(usize, Duration)],
    resumed: Option<usize>,
) -> Result<(usize, Duration), String> {
    let n: usize = mark
        .and_then(|m| m.trim().parse().ok())
        .ok_or("the guest robot asked for a reboot without saying after which step")?;
    if resumed.is_some_and(|r| n <= r) {
        return Err(format!(
            "the guest robot asked for a reboot at step {n} again (it resumed after step {})",
            resumed.unwrap_or_default()
        ));
    }
    reboots
        .iter()
        .find(|(s, _)| *s == n)
        .copied()
        .ok_or_else(|| {
            format!("the guest robot asked for a reboot after step {n}, which is not a reboot step")
        })
}

/// The window of an installed package (now or in the boot before a reboot):
/// the delivery's `run`, else where packages of the app put its window.
pub fn installed_window(run: Option<String>) -> String {
    run.unwrap_or_else(|| {
        let a = crate::app::app();
        format!("/usr/lib/{}/{}", a.id(), a.window_exe())
    })
}

#[allow(clippy::too_many_arguments)]
fn drive(
    r: &VmRun,
    spec: &VmSpec,
    run_dir: &Path,
    chan: &mut Channel,
    qmp: Option<&mut Qmp>,
    log: &mut Log,
    robot: &Path,
    app_file: &Path,
    app_name: &str,
    is_package: bool,
    cache: Option<&crate::pkg_cache::Ready>,
    resume: Option<usize>,
) -> Result<(String, i32), String> {
    let command_time = command_time(cache);
    // Delivery, each file checked by its sum.
    let robot_name = robot
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| plain_file_name(n))
        .unwrap_or_else(|| "brighella-robot".into());
    let scen_name = "scenario.toml";
    let beside = r.scenario.parent().unwrap_or(Path::new("."));
    let extra: Vec<(String, PathBuf)> = r
        .deliver
        .map(|d| {
            d.files
                .iter()
                .map(|f| (f.clone(), beside.join(f)))
                .collect()
        })
        .unwrap_or_default();
    let mut parts: Vec<(&str, &Path)> = vec![
        (robot_name.as_str(), robot),
        (scen_name, r.scenario),
        (app_name, app_file),
    ];
    parts.extend(extra.iter().map(|(n, p)| (n.as_str(), p.as_path())));
    let mut fetch = format!("set -e; mkdir -p \"$HOME/{GUEST_DIR}\"; cd \"$HOME/{GUEST_DIR}\"\n");
    for (name, path) in parts {
        chan.offer(name, path);
        let sum = sha256_of(path)?;
        let _ = writeln!(
            fetch,
            "curl -sf -o {name} http://10.0.2.2:{}/f/{name}; echo '{sum}  {name}' | sha256sum -c --quiet; chmod +x {name}",
            chan.port
        );
    }
    let (o, code) = chan.exec(&fetch, Duration::from_secs(900))?;
    if code != 0 {
        return Err(format!("delivery failed ({code}): {}", o.trim()));
    }
    log.line(&format!(
        "delivered {robot_name}, {scen_name}, {app_name}{} (sha256 checked)",
        extra
            .iter()
            .map(|(n, _)| format!(", {n}"))
            .collect::<String>()
    ));
    let window = if is_package && resume.is_some() {
        log.line("the package was installed before the reboot");
        installed_window(r.deliver.and_then(|d| d.run.clone()))
    } else if is_package {
        let tpl = spec
            .install_package
            .as_deref()
            .ok_or("the machine's description has no install_package")?;
        let cmd = format!(
            "cd \"$HOME/{GUEST_DIR}\" && {}",
            tpl.replace("{file}", &format!("./{app_name}"))
        );
        log.line(&format!("installing: {cmd}"));
        let (o, code) = chan.exec(&cmd, command_time)?;
        let _ = std::fs::write(run_dir.join("install.log"), &o);
        let _ = std::fs::write(r.out.join("vm-install.log"), &o);
        if code != 0 {
            return Err(format!(
                "the package did not install ({code}), see vm-install.log"
            ));
        }
        log.line("the package is installed (vm-install.log)");
        if cache.is_some_and(|c| !c.seeds.is_empty()) {
            log.line(&format!(
                "cache: {} package(s) taken from the seed in all",
                seed_count(chan)
            ));
        }
        // `--window` with a package: where packages of the application put
        // the window binary, unless `run` says otherwise.
        installed_window(r.deliver.and_then(|d| d.run.clone()))
    } else {
        format!("$HOME/{GUEST_DIR}/{app_name}")
    };
    // The robot inside.
    // A real login (`login:` sessions) makes a user and drives a console:
    // the guest robot runs as root (the live user's sudo needs no password).
    let sudo = if r.as_root { "$S " } else { "" };
    let mut robot_cmd = format!(
        "S=; [ \"$(id -u)\" = 0 ] || S='sudo -n'; cd \"$HOME/{GUEST_DIR}\" && {sudo}rm -rf out && {sudo}env QT_FORCE_STDERR_LOGGING=1 BRIGHELLA_CHANNEL=http://10.0.2.2:{port} ./{robot_name} --vm-guest {} --scenario {scen_name} --window \"{window}\" --out \"$HOME/{GUEST_DIR}/out\"",
        crate::scenario::LIVE_CONFIRM_FLAG,
        port = chan.port
    );
    if let Some(l) = r.language {
        let _ = write!(robot_cmd, " --language {}", shell_quote(l));
    }
    if r.update_golden {
        robot_cmd.push_str(" --update-golden");
    }
    if let Some(n) = resume {
        let _ = write!(robot_cmd, " --vm-resume {n}");
    }
    log.line(&match resume {
        Some(n) => format!("the robot runs in the guest again, from step {}", n + 1),
        None => "the robot runs in the guest".to_string(),
    });
    if r.as_root {
        robot_cmd = format!(
            "{robot_cmd}; c=$?; $S chown -R \"$(id -u):$(id -g)\" \"$HOME/{GUEST_DIR}/out\"; exit $c"
        );
    }
    let (robot_out, code) = chan.exec_clicking(&robot_cmd, Duration::from_secs(3600), qmp)?;
    let _ = std::fs::write(r.out.join("guest-robot.txt"), &robot_out);
    log.line(&format!("the guest robot ended: exit {code}"));
    // Bring everything back before the live session is gone.
    let mut collect = format!(
        "cd \"$HOME/{GUEST_DIR}\"; mkdir -p out/collected; \
         journalctl --user -b --no-pager > out/collected/journal-user.txt 2>&1; \
         sudo -n journalctl -b -p warning --no-pager > out/collected/journal-warnings.txt 2>&1; \
         sudo -n journalctl -b _UID=$(id -u) --no-pager | tail -3000 > out/collected/journal-uid.txt 2>&1; \
         cp /tmp/brighella-cmd.sh out/collected/ 2>/dev/null; \n"
    );
    for c in r.deliver.map(|d| d.collect.as_slice()).unwrap_or(&[]) {
        let _ = writeln!(
            collect,
            "for p in {}; do [ -e \"$p\" ] && cp -r --parents \"$p\" out/collected/ 2>/dev/null; done",
            guest_path(c)
        );
    }
    let _ = write!(
        collect,
        "tar -czf /tmp/brighella-out.tgz out && curl -sf --data-binary @/tmp/brighella-out.tgz http://10.0.2.2:{}/up/out.tgz",
        chan.port
    );
    let (o, c2) = chan.exec(&collect, Duration::from_secs(600))?;
    let up = chan.upload("out.tgz");
    let Some(up) = up.filter(|_| c2 == 0) else {
        return Err(format!(
            "the guest's output did not come back ({c2}): {}",
            o.trim()
        ));
    };
    // Straight into the output folder (often another file system than the
    // machine's folder: no rename across them). The guest's `out/` is the top.
    let st = Command::new("tar")
        .args(["-xzf"])
        .arg(&up)
        .arg("-C")
        .arg(r.out)
        .args([
            "--strip-components=1",
            "--no-same-owner",
            "--no-same-permissions",
        ])
        .status()
        .map_err(|e| format!("tar: {e}"))?;
    if !st.success() {
        return Err("the guest's output could not be unpacked".into());
    }
    let moved = std::fs::read_dir(r.out).map_or(0, |d| d.count());
    log.line(&format!(
        "the guest's output brought back ({moved} entries; collected/: journals, logs)"
    ));
    let report = std::fs::read_to_string(r.out.join("report.txt"))
        .unwrap_or_else(|_| format!("(the guest robot wrote no report; its output:)\n{robot_out}"));
    Ok((report, code))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LMDE: &str = r#"
name = "LMDE 7 Cinnamon, live"
iso = "lmde-7-cinnamon-64bit.iso"
iso_sha256 = "520b9de3e06871d69292f0e82a5979b62088ad83fdf4dce1d19100118a7033e4"
disk = "disk.qcow2"
memory = 6144
cpus = 4
terminal = ["ctrl+alt+t"]
setup = ["sudo apt-get install -y xdotool"]
install_package = "sudo apt-get install -y {file}"
"#;

    #[test]
    fn a_description_is_read_and_checked() {
        let s = parse_spec(LMDE).unwrap();
        assert_eq!(s.resolution, [1280, 800]);
        assert_eq!(s.memory, 6144);
        assert!(parse_spec("name = \"x\"\nterminal = [\"ctrl+alt+t\"]\n")
            .unwrap_err()
            .contains("iso, disk or kernel"));
        let bad_key = LMDE.replace("ctrl+alt+t", "ctrl+alt+terminal");
        assert!(parse_spec(&bad_key).unwrap_err().contains("terminal"));
        let outside = LMDE.replace("disk.qcow2", "../other/disk.qcow2");
        assert!(parse_spec(&outside).unwrap_err().contains("folder"));
        let abs = LMDE.replace("disk.qcow2", "/home/x/disk.qcow2");
        assert!(parse_spec(&abs).is_err());
        let sum = LMDE.replace("520b9d", "zz");
        assert!(parse_spec(&sum).unwrap_err().contains("hex"));
        let tpl = LMDE.replace("{file}", "pkg");
        assert!(parse_spec(&tpl).unwrap_err().contains("{file}"));
        assert!(parse_spec(&format!("{LMDE}qemu = \"-hostfwd\"\n")).is_err());
    }

    #[test]
    fn a_rebooting_run_writes_into_its_own_layer_never_the_disk() {
        let s = parse_spec(LMDE).unwrap();
        let (dir, run) = (Path::new("/v/x"), Path::new("/v/x/brighella"));
        let plain = qemu_args(&s, dir, run, "x").join(" ");
        assert!(plain.contains("file=/v/x/disk.qcow2,if=virtio") && plain.contains("-snapshot"));
        let layered = qemu_args_with(&s, dir, run, "x", true).join(" ");
        assert!(
            layered.contains("file=/v/x/brighella/run-disk.qcow2,if=virtio"),
            "{layered}"
        );
        assert!(!layered.contains("file=/v/x/disk.qcow2"), "{layered}");
        // -snapshot would throw the guest's writes away at the reset.
        assert!(!layered.contains("-snapshot"), "{layered}");
        // A guest reboot is a RESET of the same qemu: never -no-reboot.
        assert!(!layered.contains("-no-reboot") && !plain.contains("-no-reboot"));
        let img = layer_args(dir, run, "disk.qcow2").join(" ");
        assert_eq!(
            img,
            "create -q -f qcow2 -b /v/x/disk.qcow2 -F qcow2 /v/x/brighella/run-disk.qcow2"
        );
    }

    #[test]
    fn uefi_variables_of_a_rebooting_run_live_through_the_boot() {
        // The reboot is a reset of the same qemu: the firmware keeps writing
        // to the run's copy of the store (boot entries an image-based
        // install added stay for the next boot), the machine's own store
        // and its disk are still not written.
        let s = parse_spec(&format!("{LMDE}uefi = true\n")).unwrap();
        let (dir, run) = (Path::new("/v/x"), Path::new("/v/x/brighella"));
        let line = qemu_args_with(&s, dir, run, "x", true).join(" ");
        assert!(
            line.contains("if=pflash,format=raw,file=/v/x/brighella/ovmf-vars.fd"),
            "{line}"
        );
        assert!(!line.contains("file=/v/x/ovmf-vars.fd"), "{line}");
        assert!(
            line.contains("file=/v/x/brighella/run-disk.qcow2"),
            "{line}"
        );
        assert!(!line.contains("-snapshot"), "{line}");
    }

    #[test]
    fn a_package_is_not_installed_again_after_the_reboot() {
        assert_eq!(installed_window(Some("/opt/x/run".into())), "/opt/x/run");
        let a = crate::app::app();
        assert_eq!(
            installed_window(None),
            format!("/usr/lib/{}/{}", a.id(), a.window_exe())
        );
    }

    #[test]
    fn each_boot_keeps_its_own_files() {
        let out = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-boot-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(out.join("collected")).unwrap();
        std::fs::write(out.join("report.txt"), "boot 1\n").unwrap();
        std::fs::write(out.join("journal.txt"), "j1\n").unwrap();
        std::fs::write(out.join("collected/journal-user.txt"), "u1\n").unwrap();
        // A step's screenshot stays where it is (its number is its own).
        std::fs::write(out.join("step-02.png"), "png").unwrap();
        assert!(keep_boot_files(&out, 1).is_empty());
        assert!(!out.join("report.txt").exists());
        assert!(!out.join("collected").exists());
        assert_eq!(
            std::fs::read_to_string(out.join("boot1-report.txt")).unwrap(),
            "boot 1\n"
        );
        assert!(out.join("boot1-journal.txt").is_file());
        assert!(out.join("boot1-collected/journal-user.txt").is_file());
        assert!(out.join("step-02.png").is_file());
        // The second boot's files go next to the first's; what a boot did
        // not write (no guest-robot.txt) is not invented.
        std::fs::write(out.join("report.txt"), "boot 2\n").unwrap();
        assert!(keep_boot_files(&out, 2).is_empty());
        assert_eq!(
            std::fs::read_to_string(out.join("boot2-report.txt")).unwrap(),
            "boot 2\n"
        );
        assert!(out.join("boot1-report.txt").is_file());
        assert!(!out.join("boot2-guest-robot.txt").exists());
        // A file that cannot be kept apart is said, not lost quietly.
        std::fs::create_dir_all(out.join("collected")).unwrap();
        std::fs::create_dir_all(out.join("boot3-collected/x")).unwrap();
        let failed = keep_boot_files(&out, 3);
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(failed[0].starts_with("collected: "), "{failed:?}");
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn a_guest_reset_is_told_by_the_qmp_event() {
        assert_eq!(
            qmp_event(
                r#"{"timestamp": {"seconds": 1}, "event": "RESET", "data": {"guest": true}}"#
            ),
            Some("RESET".into())
        );
        assert_eq!(qmp_event(r#"{"return": {}}"#), None);
        assert_eq!(qmp_event("not json"), None);
        assert!(guest_restarted(&["SHUTDOWN".into(), "RESET".into()]));
        // A powered-off guest is no reboot.
        assert!(!guest_restarted(&["SHUTDOWN".into(), "STOP".into()]));
        assert!(!guest_restarted(&[]));
    }

    #[test]
    fn the_reboot_mark_names_a_reboot_step_past_the_last_one() {
        let steps = [(3, Duration::from_secs(300)), (7, Duration::from_secs(600))];
        assert_eq!(reboot_step(Some("3\n"), &steps, None), Ok(steps[0]));
        assert_eq!(reboot_step(Some("7"), &steps, Some(3)), Ok(steps[1]));
        assert!(reboot_step(None, &steps, None)
            .unwrap_err()
            .contains("without saying"));
        assert!(reboot_step(Some("x"), &steps, None).is_err());
        assert!(reboot_step(Some("5"), &steps, None)
            .unwrap_err()
            .contains("not a reboot step"));
        // The same reboot again after resuming from it: no endless loop.
        assert!(reboot_step(Some("3"), &steps, Some(3))
            .unwrap_err()
            .contains("again"));
    }

    #[test]
    fn every_boot_has_its_part_of_the_report() {
        assert_eq!(boots_report(&[], "only\n"), "only\n");
        let r = boots_report(&[("first\n".into(), 3), ("second\n".into(), 7)], "third\n");
        let b1 = r
            .find("boot 1 (until the reboot after step 3; boot1-report.txt)")
            .unwrap();
        let b2 = r
            .find("boot 2 (until the reboot after step 7; boot2-report.txt)")
            .unwrap();
        let b3 = r.find("boot 3 (after the reboot at step 7)").unwrap();
        assert!(b1 < r.find("first").unwrap() && r.find("first").unwrap() < b2);
        assert!(b2 < r.find("second").unwrap() && r.find("second").unwrap() < b3);
        assert!(r.ends_with("third\n"));
    }

    #[test]
    fn the_agent_comes_back_by_itself_after_the_reboot() {
        let s = agent_autostart_script(41234);
        assert!(s.contains("http://10.0.2.2:41234/a"), "{s}");
        assert!(
            s.contains(AGENT_AUTOSTART.trim_start_matches(".config/")) || s.contains("autostart")
        );
        assert!(s.contains("[Desktop Entry]") && s.contains("Exec=/bin/bash"));
        // It waits for the network instead of failing at once.
        assert!(s.contains("seq 90") && s.contains("sleep 2"));
        assert!(s.trim_end().ends_with("echo autostart ready"));
    }

    #[test]
    fn uefi_boots_from_firmware_and_a_copy_of_its_variables() {
        let plain = qemu_args(
            &parse_spec(LMDE).unwrap(),
            Path::new("/v/x"),
            Path::new("/v/x/b"),
            "x",
        )
        .join(" ");
        assert!(!plain.contains("pflash"));
        let s = parse_spec(&format!("{LMDE}uefi = true\n")).unwrap();
        let line = qemu_args(&s, Path::new("/v/x"), Path::new("/v/x/b"), "x").join(" ");
        assert!(
            line.contains("if=pflash,format=raw,readonly=on,file=/usr/share/"),
            "{line}"
        );
        // The run's copy, never the machine's own store.
        assert!(
            line.contains("if=pflash,format=raw,file=/v/x/b/ovmf-vars.fd"),
            "{line}"
        );
        assert!(!line.contains("file=/v/x/ovmf-vars.fd"));
        let dir = std::env::temp_dir().join(format!("bg-uefi-{}", std::process::id()));
        let run = dir.join("brighella");
        std::fs::create_dir_all(&run).unwrap();
        // No firmware: a clear error naming the package, nothing copied.
        let e = prepare_uefi_vars(&dir, &run, None).unwrap_err();
        assert!(
            e.contains("no OVMF firmware") && e.contains("edk2-ovmf"),
            "{e}"
        );
        // Firmware code unknown to the list and no store of the machine's own.
        let e = prepare_uefi_vars(&dir, &run, Some("/nowhere/OVMF_CODE.fd")).unwrap_err();
        assert!(e.contains("no variable store"), "{e}");
        assert!(!run.join("ovmf-vars.fd").exists());
        // The machine's own store: copied for the run, writable there, and
        // the machine's file stays as it was (read-only here: never opened
        // for writing).
        let own = dir.join("ovmf-vars.fd");
        std::fs::write(&own, b"boot entries").unwrap();
        std::fs::set_permissions(&own, std::os::unix::fs::PermissionsExt::from_mode(0o444))
            .unwrap();
        assert_eq!(ovmf_vars_source(&dir, None), Some(own.clone()));
        let src = prepare_uefi_vars(&dir, &run, Some(OVMF_CODE[0])).unwrap();
        assert_eq!(src, own);
        let copy = run.join("ovmf-vars.fd");
        std::fs::write(&copy, b"written by the firmware").unwrap();
        assert_eq!(std::fs::read(&own).unwrap(), b"boot entries");
        // The next run starts from the machine's store again, not the last run's.
        prepare_uefi_vars(&dir, &run, Some(OVMF_CODE[0])).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"boot entries");
        let _ = std::fs::set_permissions(&own, std::os::unix::fs::PermissionsExt::from_mode(0o644));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_qemu_line_has_no_way_into_the_host() {
        let s = parse_spec(LMDE).unwrap();
        let a = qemu_args(
            &s,
            Path::new("/v/lmde"),
            Path::new("/v/lmde/brighella"),
            "lmde",
        );
        let line = a.join(" ");
        assert!(line.contains("user,id=n0"));
        assert!(!line.contains("hostfwd") && !line.contains("guestfwd"));
        assert!(!line.contains("tcp:"), "{line}");
        // The disk is never written.
        assert!(a.iter().any(|x| x == "-snapshot"));
        assert!(line.contains("file=/v/lmde/disk.qcow2"));
        assert!(line.contains("file=/v/lmde/lmde-7-cinnamon-64bit.iso,media=cdrom,readonly=on"));
        assert!(line.contains("unix:/v/lmde/brighella/qmp.sock,server=on,wait=off"));
        assert!(line.contains("virtio-vga,xres=1280,yres=800"));
        assert!(line.contains("-display none"));
        let gl = qemu_args(
            &parse_spec(&format!(
                "{LMDE}gpu = \"gl\"\nrender_node = \"/dev/dri/renderD129\"\n"
            ))
            .unwrap(),
            Path::new("/v/lmde"),
            Path::new("/v/lmde/brighella"),
            "lmde",
        )
        .join(" ");
        assert!(gl.contains("virtio-vga-gl,xres=1280,yres=800"), "{gl}");
        assert!(gl.contains("-display egl-headless,rendernode=/dev/dri/renderD129"));
        assert!(parse_spec(&format!("{LMDE}render_node = \"/dev/dri/renderD129\"\n")).is_err());
        assert!(line.contains("ide-cd,drive=cd0,bootindex=0"));
        // Direct boot: the kernel takes the first boot place.
        let direct = format!("{LMDE}kernel = \"boot/vmlinuz\"\ninitrd = \"boot/initrd.img\"\n");
        let a = qemu_args(
            &parse_spec(&direct).unwrap(),
            Path::new("/v"),
            Path::new("/v/b"),
            "x",
        );
        assert!(a.iter().any(|x| x == "ide-cd,drive=cd0"));
        assert!(!a.join(" ").contains("bootindex"));
    }

    #[test]
    fn a_machine_with_the_host_gpu() {
        let s = parse_spec(&format!("{LMDE}gpu = \"venus\"\n")).unwrap();
        let line = qemu_args(&s, Path::new("/v/x"), Path::new("/v/x/b"), "x").join(" ");
        assert!(
            line.contains("virtio-vga-gl,xres=1280,yres=800,blob=on,hostmem=2G,venus=on"),
            "{line}"
        );
        assert!(line.contains("-display egl-headless"));
        assert!(line.contains("memory-backend-memfd,id=mem0,size="));
        assert!(line.contains("-machine memory-backend=mem0"));
        assert!(!line.contains("-display none"));
        let s = parse_spec(&format!("{LMDE}gpu = \"virgl\"\n")).unwrap();
        let line = qemu_args(&s, Path::new("/v/x"), Path::new("/v/x/b"), "x").join(" ");
        assert!(line.contains("virtio-vga-gl,") && !line.contains("venus"));
        assert!(parse_spec(&format!("{LMDE}gpu = \"nvidia\"\n")).is_err());
        let s = parse_spec(&format!("{LMDE}debs = \"debs\"\n")).unwrap();
        assert_eq!(s.debs.as_deref(), Some("debs"));
        assert!(parse_spec(&format!("{LMDE}debs = \"/var/cache\"\n")).is_err());
    }

    #[test]
    fn a_qemu_using_the_folder_is_foreign() {
        let dir = Path::new("/home/u/VMs/lmde");
        let iso = vec![dir.join("lmde.iso")];
        let v = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        // start-vm.sh: relative paths, started in the folder.
        let manual = v("qemu-system-x86_64 -name lmde7 -drive file=disk.qcow2");
        assert!(qemu_uses(&manual, Some(dir), dir, &iso));
        assert!(!qemu_uses(
            &manual,
            Some(Path::new("/home/u/VMs/ventoy")),
            dir,
            &iso
        ));
        let abs = v("/usr/bin/qemu-system-x86_64 -qmp unix:/home/u/VMs/lmde/qmp.sock");
        assert!(qemu_uses(&abs, None, dir, &iso));
        let other = v("qemu-system-x86_64 -cdrom /home/u/VMs/ventoy/x.iso");
        assert!(!qemu_uses(&other, Some(Path::new("/")), dir, &iso));
        // A folder whose name only starts the same is another machine.
        let near = v("qemu-system-x86_64 -cdrom /home/u/VMs/lmde-old/x.iso");
        assert!(!qemu_uses(&near, None, dir, &iso));
        // A program that is not qemu is never foreign.
        let vim = v("vim /home/u/VMs/lmde/notes");
        assert!(!qemu_uses(&vim, Some(dir), dir, &iso));
    }

    #[test]
    fn keys_and_the_typed_line() {
        assert_eq!(qcodes("ctrl+alt+t").unwrap(), vec!["ctrl", "alt", "t"]);
        assert!(qcodes("ctrl+banana").is_none());
        assert_eq!(char_keys('A').unwrap(), vec!["shift", "a"]);
        assert_eq!(char_keys('&').unwrap(), vec!["shift", "7"]);
        assert_eq!(char_keys('/').unwrap(), vec!["slash"]);
        assert!(char_keys('й').is_none());
        let l = bootstrap_line(40123);
        assert!(l.contains("10.0.2.2:40123/a"));
        assert!(l.chars().all(|c| char_keys(c).is_some()), "{l}");
        let a = agent_script(40123);
        assert!(a.contains("H=http://10.0.2.2:40123") && a.contains("__EXIT="));
        let u = console_user_script(40123, "bgarch");
        assert!(u.contains("useradd -m -G wheel bgarch") && u.contains("su - bgarch -c"));
        assert!(u.contains("10.0.2.2:40123/a"));
        // Lingering gives the user a manager and a runtime folder; su does not
        // say where it is.
        assert!(u.contains("XDG_RUNTIME_DIR=/run/user/$(id -u)"));
        let l = console_user_line(40123);
        assert!(l.len() < 80 && l.contains("10.0.2.2:40123/f/console-user.sh"));
        assert!(l.chars().all(|c| char_keys(c).is_some()), "{l}");
    }

    #[test]
    fn the_newest_match_is_delivered() {
        assert!(glob_match("*.AppImage", "Rexon-0.1.3-x86_64.AppImage"));
        assert!(glob_match(
            "Rexon-*-x86_64.AppImage",
            "Rexon-0.1.4-x86_64.AppImage"
        ));
        assert!(!glob_match("*.AppImage", "Rexon.AppImage.zsync"));
        assert!(is_package_file(Path::new("/x/rexon_0.1.3_amd64.deb")));
        assert!(!is_package_file(Path::new("/x/Rexon.AppImage")));
        assert!(glob_match("a*b*c", "a__b__c") && !glob_match("a*b*c", "acb"));
        let d = std::env::temp_dir().join(format!("brighella-vm-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let old = d.join("A-1.AppImage");
        let new = d.join("A-2.AppImage");
        std::fs::write(&old, b"1").unwrap();
        std::fs::write(&new, b"2").unwrap();
        let t = std::time::SystemTime::now() - Duration::from_secs(100);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(t)
            .unwrap();
        let pat = format!("{}/*.AppImage", d.display());
        assert_eq!(newest_match(&pat, Path::new("/")).unwrap(), new);
        assert!(newest_match(&format!("{}/*.deb", d.display()), Path::new("/")).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn deliver_and_vm_are_checked_together() {
        let d = |a: Option<&str>, p: Option<&str>, run: Option<&str>| Deliver {
            appimage: a.map(str::to_string),
            package: p.map(str::to_string),
            run: run.map(str::to_string),
            collect: vec!["~/.cache/rexon".into()],
            files: Vec::new(),
        };
        assert!(check_stand(Some("lmde"), Some(&d(Some("x.AppImage"), None, None)), None).is_ok());
        assert!(check_stand(None, Some(&d(Some("x"), None, None)), None).is_err());
        assert!(check_stand(Some("lmde"), Some(&d(Some("a"), Some("b"), None)), None).is_err());
        assert!(
            check_stand(Some("lmde"), Some(&d(None, Some("p.deb"), None)), None)
                .unwrap_err()
                .contains("run")
        );
        assert!(check_stand(
            Some("lmde"),
            Some(&d(None, Some("p.deb"), Some("/usr/bin/x"))),
            None
        )
        .is_ok());
        assert!(check_stand(Some("../etc"), None, None).is_err());
        assert!(check_stand(Some("lmde"), None, Some("mate")).is_err());
        assert!(check_stand(Some("lmde"), None, Some("cinnamon")).is_ok());
        let mut files = d(Some("x.AppImage"), None, None);
        files.files = vec!["waywallen-x11".into(), "clip.mp4".into()];
        assert!(check_stand(Some("lmde"), Some(&files), None).is_ok());
        files.files = vec!["../secret".into()];
        assert!(check_stand(Some("lmde"), Some(&files), None).is_err());
        let mut bad = d(Some("x"), None, None);
        bad.collect = vec!["~/../../etc".into()];
        assert!(check_stand(Some("lmde"), Some(&bad), None).is_err());
        bad.collect = vec!["/tmp/$(rm)".into()];
        assert!(check_stand(Some("lmde"), Some(&bad), None).is_err());
    }

    #[test]
    fn a_still_screen_is_the_same_with_a_ticking_clock() {
        let mut a = vec![10u8; 64 * 40];
        let b = a.clone();
        assert!(same_screen(&a, &b));
        for x in a.iter_mut().take(5) {
            *x = 200;
        }
        assert!(same_screen(&a, &b));
        for x in a.iter_mut().take(100) {
            *x = 200;
        }
        assert!(!same_screen(&a, &b));
    }

    #[test]
    fn the_guest_root_helper_runs_as_root_whatever_the_sudo() {
        // A POSIX shell takes the helper; as root it runs the command as is.
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{AS_ROOT} type s >/dev/null && echo defined"))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "defined");
        // sudo -n first, then the live user's empty password.
        assert!(AS_ROOT.contains("sudo -n true") && AS_ROOT.contains("echo | sudo -S"));
    }

    #[test]
    fn a_vnc_frame_becomes_a_png() {
        use std::io::{Read, Write};
        let dir = std::env::temp_dir().join(format!("bg-vnc-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let sock = dir.join("vnc.sock");
        let _ = std::fs::remove_file(&sock);
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut b = [0u8; 64];
            c.write_all(b"RFB 003.008\n").unwrap();
            c.read_exact(&mut b[..12]).unwrap();
            c.write_all(&[1, 1]).unwrap(); // one type: none
            c.read_exact(&mut b[..1]).unwrap();
            c.write_all(&[0, 0, 0, 0]).unwrap();
            c.read_exact(&mut b[..1]).unwrap(); // shared
            let mut init = vec![0, 2, 0, 1];
            init.extend([0u8; 16]);
            init.extend([0, 0, 0, 1, b'q']);
            c.write_all(&init).unwrap();
            c.read_exact(&mut b[..20]).unwrap(); // pixel format
            c.read_exact(&mut b[..8]).unwrap(); // encodings: raw
            c.read_exact(&mut b[..10]).unwrap(); // update request
            let mut upd = vec![0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0];
            upd.extend([0x30, 0x20, 0x10, 0, 0xff, 0xff, 0xff, 0]); // BGRX ×2
            c.write_all(&upd).unwrap();
        });
        let png = dir.join("s.png");
        vnc_grab(&sock, &png).unwrap();
        server.join().unwrap();
        let img = image::open(&png).unwrap().to_rgb8();
        assert_eq!((img.width(), img.height()), (2, 1));
        assert_eq!(img.get_pixel(0, 0).0, [0x10, 0x20, 0x30]);
        assert_eq!(img.get_pixel(1, 0).0, [0xff, 0xff, 0xff]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_guest_click_is_read_and_scaled() {
        assert_eq!(parse_click("640 400"), Some((640, 400)));
        assert_eq!(parse_click("640"), None);
        assert_eq!(parse_click("1 2 3"), None);
        assert_eq!(tablet_axes(0, 0, [1280, 800]), (0, 0));
        assert_eq!(tablet_axes(1279, 799, [1280, 800]), (32767, 32767));
        assert_eq!(tablet_axes(5000, 5000, [1280, 800]), (32767, 32767));
    }

    #[test]
    fn guest_keys_are_combinations_of_known_keys() {
        assert_eq!(
            parse_keys("meta_l+n tab ret"),
            Some(vec![
                vec!["meta_l".to_string(), "n".to_string()],
                vec!["tab".into()],
                vec!["ret".into()]
            ])
        );
        assert_eq!(parse_keys("tab rm -rf"), None);
        assert_eq!(parse_keys("  "), None);
    }

    #[test]
    fn a_phrase_is_found_on_one_line_of_ocr() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
                   5\t1\t1\t1\t1\t1\t100\t50\t60\t20\t90\tCopy\n\
                   5\t1\t2\t1\t1\t1\t400\t50\t60\t20\t90\tDismiss\n\
                   5\t1\t3\t1\t1\t1\t100\t200\t60\t20\t90\tCopy\n\
                   5\t1\t3\t1\t1\t2\t170\t200\t80\t20\t90\treport.\n";
        // the lone "Copy" of block 1 is not the phrase; block 3's line is
        assert_eq!(ocr_find(tsv, "Copy report", 1), Some((175, 210)));
        assert_eq!(ocr_find(tsv, "copy REPORT", 2), Some((87, 105)));
        assert_eq!(ocr_find(tsv, "Скопировать отчёт", 1), None);
        assert_eq!(ocr_find(tsv, "", 1), None);
    }

    #[test]
    fn ocr_reads_a_button_on_a_picture() {
        // the host's own tools; a machine without them skips
        if Command::new("tesseract").arg("--version").output().is_err()
            || Command::new("magick").arg("-version").output().is_err()
        {
            return;
        }
        let dir = std::env::temp_dir().join(format!("brighella-ocr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("shot.png");
        let ok = Command::new("magick")
            .args([
                "-size",
                "640x120",
                "xc:white",
                "-fill",
                "black",
                "-pointsize",
                "16",
            ])
            .args([
                "-annotate",
                "+40+70",
                "Dismiss",
                "-annotate",
                "+400+70",
                "Copy report",
            ])
            .arg(&png)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let (x, y) = ocr_screen(&png, "Copy report").unwrap();
        assert!((400..520).contains(&x) && (50..80).contains(&y), "{x} {y}");
        assert!(ocr_screen(&png, "Скопировать отчёт").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn kept_guest_folders_have_plain_files() {
        assert_eq!(
            cache_file("/var/cache/libdnf5").as_deref(),
            Some("cache/var_cache_libdnf5.tgz")
        );
        assert_eq!(
            cache_file("/var/cache/apt/archives").as_deref(),
            Some("cache/var_cache_apt_archives.tgz")
        );
        assert_eq!(cache_file("var/cache"), None);
        assert_eq!(cache_file("/var/../etc"), None);
        assert_eq!(cache_file("/var/ca che"), None);
        let spec = parse_spec("name = \"x\"\niso = \"a.iso\"\nterminal = [\"ctrl+alt+t\"]\ncache = [\"/var/cache/libdnf5\"]\n").unwrap();
        assert_eq!(spec.cache, ["/var/cache/libdnf5"]);
    }

    #[test]
    fn console_directives_are_read_and_checked() {
        let c = console_cmd("#OFFER a.AppImage=/tmp/x/a.AppImage\n#SHOT s1.png\n#KEYS ctrl+alt+f3\n#TIMEOUT 60\necho hi\n").unwrap();
        assert_eq!(
            c.offers,
            [("a.AppImage".to_string(), PathBuf::from("/tmp/x/a.AppImage"))]
        );
        assert_eq!(c.shots, ["s1.png"]);
        assert_eq!(c.keys, ["ctrl+alt+f3"]);
        assert_eq!(c.timeout_s, Some(60));
        assert!(console_cmd("#OFFER ../a=/x").is_err());
        assert!(console_cmd("#OFFER a=relative").is_err());
        assert!(console_cmd("#SHOT ../s.png").is_err());
        assert!(console_cmd("#KEYS nosuchkey+q").is_err());
        assert_eq!(console_cmd("echo plain").unwrap(), ConsoleCmd::default());
    }
}

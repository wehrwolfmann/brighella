//! A package cache on the host for the machines of the VM stand: one for
//! all of them, described in `<vms>/pkg-cache.toml` (`<vms>` —
//! `$BRIGHELLA_VM_DIR` or `~/VMs`):
//!
//! ```toml
//! [[cache]]
//! kind = "apt"
//! port = 3142                          # 127.0.0.1, 10.0.2.2 in the guest
//! seed = ["~/build/pkg-ci/dl/pkgcache/debian-trixie"]
//! ```
//!
//! No file — no cache; a guest without apt-get runs without it.
//!
//! A live session forgets everything: every run downloads the programs the
//! robot needs and the dependencies of the delivered package again, and a
//! slow network turns that into hours. The cache keeps them on the host:
//!
//!   * `kind = "apt"`: apt-cacher-ng in a podman container of its own
//!     (`brighella-pkg-cache-apt`, image `localhost/brighella-pkg-cache:apt`
//!     built from `debian:trixie` on first use); nothing is installed on the
//!     host. Its data is `<vms>/.pkg-cache/apt` (`<vms>` — `$BRIGHELLA_VM_DIR`
//!     or `~/VMs`), shared by every machine. The port is published on
//!     127.0.0.1 only; the guest of the user network sees it as `10.0.2.2`.
//!     The container stays up after the run (the next run reuses it):
//!     `podman stop brighella-pkg-cache-apt` stops it.
//!   * In the guest, before `setup`: apt goes through the proxy
//!     (`/etc/apt/apt.conf.d/00brighella-cache`), and `https://` sources are
//!     rewritten to apt-cacher-ng's `http://HTTPS///` form, so they are
//!     cached too (the release files stay signed: apt still checks them).
//!     A proxy the guest cannot reach is dropped again, the run goes on
//!     without the cache and says so; so does a guest without apt-get.
//!   * `seed`: folders of packages the host already has (the package
//!     builds' download caches, apt's own file names). The container serves
//!     them read-only as `/brighella-seed/<n>/` (apt-cacher-ng's
//!     `LocalDirs`), and in the guest `apt-get` is wrapped
//!     (`/usr/local/sbin/apt-get`, first in sudo's path): before an
//!     `install`/`upgrade` it asks apt which files it would download
//!     (`--print-uris`) and puts the ones the seed has into
//!     `/var/cache/apt/archives/`; apt checks their sums itself and
//!     downloads whatever is missing or different. So a package the host
//!     already has never goes over the network. (apt-cacher-ng's own import
//!     of `_import/` did not take such files: 3.7.5 fingerprints them with
//!     MD5/SHA1/SHA512 and left every one behind against SHA256 indexes.)
//!
//! dnf and zypper (Fedora, openSUSE machines) are the next kinds; the file
//! refuses them for now rather than seeming to cache them.

use serde::Deserialize;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The kind of cache: the package manager of the guest.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CacheKind {
    /// Debian, Ubuntu, Mint, LMDE…: apt-cacher-ng.
    Apt,
}

impl CacheKind {
    pub fn name(self) -> &'static str {
        match self {
            CacheKind::Apt => "apt",
        }
    }
}

/// One `[[cache]]` of `pkg-cache.toml`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PkgCache {
    pub kind: CacheKind,
    /// The port on 127.0.0.1 (`10.0.2.2` in the guest).
    #[serde(default = "default_port")]
    pub port: u16,
    /// Folders of packages already on the host (`~/` allowed), served to
    /// the guest from the cache's container.
    #[serde(default)]
    pub seed: Vec<String>,
}

fn default_port() -> u16 {
    3142
}

/// The host's file of caches.
pub const CONFIG_FILE: &str = "pkg-cache.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostConfig {
    #[serde(default)]
    cache: Vec<PkgCache>,
}

/// The checks of one cache.
pub fn check(c: &PkgCache) -> Result<(), String> {
    if c.port < 1024 {
        return Err(format!("{CONFIG_FILE}: port 1024 or more"));
    }
    for s in &c.seed {
        if s.trim().is_empty() || !(s.starts_with('/') || s.starts_with("~/")) {
            return Err(format!(
                "{CONFIG_FILE}: seed \"{s}\": an absolute path or ~/…"
            ));
        }
    }
    Ok(())
}

/// Parses and checks `pkg-cache.toml`: one cache per kind.
pub fn parse_host_config(text: &str) -> Result<Vec<PkgCache>, String> {
    let h: HostConfig = toml::from_str(text).map_err(|e| format!("{CONFIG_FILE}: {e}"))?;
    let mut kinds = std::collections::BTreeSet::new();
    for c in &h.cache {
        check(c)?;
        if !kinds.insert(c.kind.name()) {
            return Err(format!(
                "{CONFIG_FILE}: two caches of kind {}",
                c.kind.name()
            ));
        }
    }
    Ok(h.cache)
}

/// `<vms>/pkg-cache.toml`; no file — no caches.
pub fn read_host_config(vms: &Path) -> Result<Vec<PkgCache>, String> {
    match std::fs::read_to_string(vms.join(CONFIG_FILE)) {
        Ok(t) => parse_host_config(&t),
        Err(_) => Ok(Vec::new()),
    }
}

pub fn container_name(kind: CacheKind) -> String {
    format!("brighella-pkg-cache-{}", kind.name())
}

pub fn image_name(kind: CacheKind) -> String {
    format!("localhost/brighella-pkg-cache:{}", kind.name())
}

/// The cache's data folder.
pub fn data_dir(vms: &Path, kind: CacheKind) -> PathBuf {
    vms.join(".pkg-cache").join(kind.name())
}

/// The image's Containerfile.
pub fn containerfile(kind: CacheKind) -> &'static str {
    match kind {
        CacheKind::Apt => concat!(
            "FROM docker.io/library/debian:trixie\n",
            "RUN apt-get -o Acquire::Languages=none update \\\n",
            " && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends",
            " apt-cacher-ng ca-certificates \\\n",
            " && rm -rf /var/lib/apt/lists/*\n",
            "EXPOSE 3142\n",
        ),
    }
}

/// `podman run` arguments of the cache container: the port on the
/// loopback only, the data folder as the cache. apt-cacher-ng's settings
/// are its arguments (the image is only Debian with the program):
/// `AllowUserPorts` lets through the `http://HTTPS///host/…` form of the
/// https sources (port 443), refused with "confusing proxy mode or
/// prohibited port" otherwise.
/// The seed folders, read-only, are `/seed/<n>` in the container, served
/// as `/brighella-seed/<n>/`. The whole line is the container's label
/// `brighella.args`: a container made with other arguments (another seed,
/// port) is made again.
pub fn podman_run_args(c: &PkgCache, data: &Path, seeds: &[PathBuf]) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "-p".into(),
        format!("127.0.0.1:{}:3142", c.port),
        "-v".into(),
        format!("{}:/var/cache/apt-cacher-ng", data.display()),
    ];
    for (i, s) in seeds.iter().enumerate() {
        a.push("-v".into());
        a.push(format!("{}:/seed/{i}:ro", s.display()));
    }
    a.extend(
        [
            image_name(c.kind).as_str(),
            "/usr/sbin/apt-cacher-ng",
            "-c",
            "/etc/apt-cacher-ng",
            "ForeGround=1",
            "CacheDir=/var/cache/apt-cacher-ng",
            "LogDir=/var/cache/apt-cacher-ng/_logs",
            "AllowUserPorts=80 443",
            "LocalDirs=brighella-seed /seed",
        ]
        .map(String::from),
    );
    let label = a.join(" ");
    let mut full: Vec<String> = vec![
        "run".into(),
        "-d".into(),
        "--name".into(),
        container_name(c.kind),
        "--label".into(),
        format!("brighella.args={label}"),
    ];
    full.extend(a);
    full
}

/// The guest's side, run once before `setup`: apt through the proxy, the
/// https sources in the proxy's form, `apt-get` wrapped to take the seed
/// (`seeds` folders); a proxy the guest cannot reach is dropped again.
/// Prints `cache: on` or why not.
pub fn guest_script(c: &PkgCache, seeds: usize) -> String {
    match c.kind {
        CacheKind::Apt => {
            let mut s = format!(
                "p=http://10.0.2.2:{port}\n\
                 if ! command -v apt-get >/dev/null; then\n\
                 echo 'cache: no apt-get in the guest'\n\
                 elif curl -sf -m 10 -o /dev/null \"$p/acng-report.html\"; then\n\
                 echo \"Acquire::http::Proxy \\\"$p\\\";\" | sudo tee /etc/apt/apt.conf.d/00brighella-cache >/dev/null\n\
                 for f in /etc/apt/sources.list /etc/apt/sources.list.d/*.list /etc/apt/sources.list.d/*.sources; do\n\
                 [ -f \"$f\" ] && sudo sed -i -E 's#https://#http://HTTPS///#g' \"$f\"\n\
                 done\n",
                port = c.port
            );
            if seeds > 0 {
                s.push_str(&format!(
                    "sudo tee /usr/local/sbin/apt-get >/dev/null <<'BRIGHELLA_SEED'\n{}BRIGHELLA_SEED\n\
                     sudo chmod 755 /usr/local/sbin/apt-get\n",
                    seed_wrapper(c.port, seeds)
                ));
            }
            s.push_str(
                "echo 'cache: on'\n\
                 else\n\
                 sudo rm -f /etc/apt/apt.conf.d/00brighella-cache\n\
                 echo 'cache: unreachable'\n\
                 fi",
            );
            s
        }
    }
}

/// The guest's `/usr/local/sbin/apt-get`: before an install or upgrade,
/// the files apt would download that a seed folder has are put into apt's
/// archives (apt checks their sums); then the real apt-get.
pub fn seed_wrapper(port: u16, seeds: usize) -> String {
    format!(
        "#!/bin/sh\n\
         # Brighella's VM stand: packages the host already has come from its\n\
         # seed folders (apt checks their sums), the rest through the cache.\n\
         case \" $* \" in\n\
         *\" install \"*|*\" upgrade \"*|*\" dist-upgrade \"*|*\" full-upgrade \"*)\n\
         a=/var/cache/apt/archives\n\
         /usr/bin/apt-get \"$@\" --print-uris -qq 2>/dev/null | while read -r uri name size sum; do\n\
         case \"$name\" in *.deb) ;; *) continue ;; esac\n\
         [ -s \"$a/$name\" ] && continue\n\
         q=$(printf %s \"$name\" | sed 's/%/%25/g')\n\
         n=0\n\
         while [ $n -lt {seeds} ]; do\n\
         if curl -sf -o \"$a/partial/$name\" \"http://10.0.2.2:{port}/brighella-seed/$n/$q\"; then\n\
         mv \"$a/partial/$name\" \"$a/$name\"; echo \"$name\" >> /tmp/brighella-seed.log; break\n\
         fi\n\
         rm -f \"$a/partial/$name\"\n\
         n=$((n + 1))\n\
         done\n\
         done\n\
         ;;\n\
         esac\n\
         exec /usr/bin/apt-get \"$@\"\n"
    )
}

fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(p),
    }
}

/// Closes every descriptor above stderr in the child before exec.
///
/// The cache container outlives the run that started it, and podman hands
/// its own open descriptors on to conmon and fuse-overlayfs. A descriptor the
/// caller inherited without close-on-exec (the slot lock of a build queue such
/// as heavy-run) would then stay held for as long as the container runs, and
/// the queue would lose that slot for hours.
fn without_inherited_fds(cmd: &mut Command) -> &mut Command {
    use std::os::unix::process::CommandExt;
    // SAFETY: close_range is async-signal-safe and touches no memory.
    // The raw system call, not glibc's wrapper: that one exists only from
    // glibc 2.34, and a robot linked against an older C library (the
    // AppImage's glibc 2.28 sysroot) failed with "undefined reference to
    // close_range". On a kernel without it (before 5.9) the call fails with
    // ENOSYS and the descriptors stay as they were.
    unsafe {
        cmd.pre_exec(|| {
            libc::syscall(
                libc::SYS_close_range,
                3 as libc::c_uint,
                libc::c_uint::MAX,
                0 as libc::c_uint,
            );
            Ok(())
        })
    }
}

fn podman(args: &[&str]) -> Result<(bool, String), String> {
    let o = without_inherited_fds(&mut Command::new("podman"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("podman: {e}"))?;
    let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&o.stderr));
    Ok((o.status.success(), s))
}

fn http(port: u16, req: &str, timeout: Duration) -> Result<String, String> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(timeout)).ok();
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// A cache that is up on the host.
pub struct Ready {
    pub cfg: PkgCache,
    pub data: PathBuf,
    /// The seed folders that exist, `/brighella-seed/<n>/` in this order.
    pub seeds: Vec<PathBuf>,
}

/// Brings the cache up: the image (built once), the container (started,
/// or made again when its arguments changed), the port answering.
/// `say` gets the lines for the run's log.
pub fn ensure(c: &PkgCache, vms: &Path, say: &mut dyn FnMut(String)) -> Result<Ready, String> {
    check(c)?;
    let data = data_dir(vms, c.kind);
    std::fs::create_dir_all(&data).map_err(|e| format!("{}: {e}", data.display()))?;
    let seeds: Vec<PathBuf> = c
        .seed
        .iter()
        .map(|s| expand(s))
        .filter(|p| {
            let ok = p.is_dir();
            if !ok {
                say(format!(
                    "cache: seed folder {} is missing, left out",
                    p.display()
                ));
            }
            ok
        })
        .collect();
    let image = image_name(c.kind);
    if !podman(&["image", "exists", &image])?.0 {
        let ctx = data.join("_image");
        std::fs::create_dir_all(&ctx).map_err(|e| e.to_string())?;
        std::fs::write(ctx.join("Containerfile"), containerfile(c.kind))
            .map_err(|e| e.to_string())?;
        say(format!("cache: building the image {image} (once)"));
        let ctx_s = ctx.to_string_lossy().into_owned();
        let (ok, out) = podman(&["build", "-t", &image, &ctx_s])?;
        if !ok {
            let tail: Vec<&str> = out.lines().rev().take(5).collect();
            return Err(format!(
                "cache: the image did not build: {}",
                tail.join(" | ")
            ));
        }
    }
    let name = container_name(c.kind);
    let args = podman_run_args(c, &data, &seeds);
    let want_label = args
        .iter()
        .find_map(|a| a.strip_prefix("brighella.args="))
        .unwrap_or_default()
        .to_string();
    let (exists, state) = podman(&[
        "container",
        "inspect",
        "-f",
        "{{.State.Running}} {{index .Config.Labels \"brighella.args\"}}",
        &name,
    ])?;
    let state = state.trim();
    let (running, label) = state.split_once(' ').unwrap_or((state, ""));
    if exists && label != want_label {
        say(format!(
            "cache: container {name} has other arguments, made again"
        ));
        podman(&["rm", "-f", &name])?;
    }
    if !exists || label != want_label {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let (ok, out) = podman(&refs)?;
        if !ok {
            return Err(format!(
                "cache: the container did not start: {}",
                out.trim()
            ));
        }
        say(format!(
            "cache: container {name} started (data {}, {} seed folder(s))",
            data.display(),
            seeds.len()
        ));
    } else if running != "true" {
        let (ok, out) = podman(&["start", &name])?;
        if !ok {
            return Err(format!("cache: podman start {name}: {}", out.trim()));
        }
        say(format!("cache: container {name} started again"));
    }
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let probe = "GET /acng-report.html HTTP/1.0\r\n\r\n";
        if http(c.port, probe, Duration::from_secs(5)).is_ok_and(|r| r.starts_with("HTTP/1.")) {
            break;
        }
        if Instant::now() > end {
            return Err(format!(
                "cache: nothing answers on 127.0.0.1:{} in 30 s",
                c.port
            ));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Ok(Ready {
        cfg: c.clone(),
        data,
        seeds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_file_is_read_and_checked() {
        let ok = "[[cache]]\nkind = \"apt\"\nseed = [\"~/build/x/pkgcache\"]\n";
        let v = parse_host_config(ok).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].kind, v[0].port), (CacheKind::Apt, 3142));
        assert!(parse_host_config("").unwrap().is_empty());
        assert!(parse_host_config("[[cache]]\nkind = \"dnf\"\n").is_err());
        assert!(parse_host_config("[[cache]]\nkind = \"apt\"\nproxy = 1\n").is_err());
        assert!(parse_host_config(&ok.replace("~/build", "build"))
            .unwrap_err()
            .contains("seed"));
        assert!(parse_host_config("[[cache]]\nkind = \"apt\"\nport = 80\n").is_err());
        assert!(parse_host_config(&format!("{ok}{ok}"))
            .unwrap_err()
            .contains("two"));
        let none = std::env::temp_dir().join("brighella-no-such-vms-dir");
        assert!(read_host_config(&none).unwrap().is_empty());
    }

    #[test]
    fn the_container_listens_on_the_loopback_only() {
        let c: PkgCache = toml::from_str("kind = \"apt\"\nport = 3150").unwrap();
        let seeds = [PathBuf::from("/b/p1"), PathBuf::from("/b/p2")];
        let a = podman_run_args(&c, Path::new("/v/.pkg-cache/apt"), &seeds);
        let i = a.iter().position(|x| x == "-p").unwrap();
        assert_eq!(a[i + 1], "127.0.0.1:3150:3142");
        let has = |x: &str| a.iter().any(|y| y == x);
        assert!(has("/v/.pkg-cache/apt:/var/cache/apt-cacher-ng"));
        // The seed is read-only in the container.
        assert!(has("/b/p1:/seed/0:ro") && has("/b/p2:/seed/1:ro"));
        assert!(has("localhost/brighella-pkg-cache:apt"));
        assert!(has("AllowUserPorts=80 443"));
        assert!(has("LocalDirs=brighella-seed /seed"));
        // The label carries the arguments: another seed makes another label.
        let label = |a: &[String]| a.iter().find(|x| x.starts_with("brighella.args=")).cloned();
        let other = podman_run_args(&c, Path::new("/v/.pkg-cache/apt"), &seeds[..1]);
        assert!(label(&a).unwrap().contains("/b/p2:/seed/1:ro"));
        assert_ne!(label(&a), label(&other));
        assert_eq!(
            data_dir(Path::new("/v"), CacheKind::Apt),
            PathBuf::from("/v/.pkg-cache/apt")
        );
    }

    #[test]
    fn the_guest_goes_through_the_proxy_or_without_it() {
        let c: PkgCache = toml::from_str("kind = \"apt\"").unwrap();
        let s = guest_script(&c, 0);
        assert!(s.contains("p=http://10.0.2.2:3142"));
        assert!(s.contains("Acquire::http::Proxy"));
        assert!(s.contains("s#https://#http://HTTPS///#g"));
        // An unreachable proxy is removed, not left to break apt.
        assert!(s.contains("rm -f /etc/apt/apt.conf.d/00brighella-cache"));
        // A guest of another family is left alone.
        assert!(s.contains("command -v apt-get"));
        // No seed, no wrapper.
        assert!(!s.contains("/usr/local/sbin/apt-get"));
        assert!(guest_script(&c, 2).contains("/usr/local/sbin/apt-get"));
    }

    #[test]
    fn the_wrapper_takes_the_seed_then_runs_apt() {
        let w = seed_wrapper(3142, 2);
        assert!(w.starts_with("#!/bin/sh\n"));
        assert!(w.contains("--print-uris"));
        assert!(w.contains("http://10.0.2.2:3142/brighella-seed/$n/$q"));
        assert!(w.contains("[ $n -lt 2 ]"));
        assert!(w.contains(">> /tmp/brighella-seed.log"));
        // apt's file names carry the epoch as %3a: a literal % in the URL.
        assert!(w.contains("sed 's/%/%25/g'"));
        assert!(w.trim_end().ends_with("exec /usr/bin/apt-get \"$@\""));
        // A shell check of the wrapper itself.
        let st = std::process::Command::new("sh")
            .args(["-n", "-c", &w])
            .status()
            .unwrap();
        assert!(st.success());
    }

    #[test]
    fn children_do_not_inherit_the_callers_descriptors() {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        // A descriptor without close-on-exec, as a build queue's slot lock is.
        // The flag is cleared in the child only, after the fork: cleared here,
        // in the test process, a parallel test calling
        // keep_inherited_fds_from_children() could set it again before the
        // first child starts, and that child would report "closed".
        let f = std::fs::File::open("/dev/null").unwrap();
        let fd = f.as_raw_fd();
        let inheriting = |cmd: &mut Command| {
            // SAFETY: fcntl is async-signal-safe and touches no memory.
            unsafe {
                cmd.pre_exec(move || {
                    libc::fcntl(fd, libc::F_SETFD, 0);
                    Ok(())
                });
            }
        };
        let probe = format!("test -e /proc/self/fd/{fd} && echo held || echo closed");
        let mut plain = Command::new("sh");
        inheriting(&mut plain);
        let plain = plain.args(["-c", &probe]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&plain.stdout).trim(), "held");
        // pre_exec closures run in the order they were added: the descriptor
        // is made inheritable first, then without_inherited_fds closes it.
        let mut guarded = Command::new("sh");
        inheriting(&mut guarded);
        let guarded = without_inherited_fds(&mut guarded)
            .args(["-c", &probe])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&guarded.stdout).trim(), "closed");
    }
}

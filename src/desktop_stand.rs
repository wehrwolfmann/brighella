//! The desktop stand of the accessibility robot (`[stand] desktop = "mate"`,
//! `src/bin/rexon-a11y-robot.rs`): instead of the Rexon window, a desktop on
//! the stand's own X server — a compositing window manager, the file
//! manager's desktop window with the icons, and the waywallen daemon showing
//! a wallpaper through the display client the scenario picks. The robot
//! clicks at points of the screen (XTest), compares areas of the screen
//! before and after, and reads the logs of the stand's processes: what a
//! person checks by hand when wallpaper clicks pass through the icons.
//!
//! Everything that decides lives here, without X or sockets, so it is tested
//! by `cargo test-core`: which programs a desktop needs, the settings it gets,
//! the display manifest that makes the daemon start the chosen client, how an
//! empty spot of the desktop is found from the icon window's alpha, and the
//! small WebSocket client codec the robot uses to tell the daemon what to show.

use prost::Message;

use crate::proto::control as pb;

/// The desktops the stand can raise.
pub const DESKTOP_KINDS: &[&str] = &["mate"];

/// Programs a desktop stand of `kind` needs (looked up in PATH). A machine
/// without one of them (a CI image with no MATE) skips the scenario.
pub fn programs(kind: &str) -> Vec<&'static str> {
    let mut p = vec!["Xvfb", "dbus-daemon", "gsettings", "xdotool", "import"];
    if kind == "mate" {
        p.extend(["marco", "caja"]);
    }
    p
}

/// The names of `programs` that `exists` does not find.
pub fn missing(programs: &[&str], exists: &dyn Fn(&str) -> bool) -> Vec<String> {
    programs
        .iter()
        .filter(|p| !exists(p))
        .map(|p| p.to_string())
        .collect()
}

/// The settings (schema, key, value — GVariant text) written into the
/// stand's own dconf before the desktop starts: the file manager draws the
/// icons but not a background of its own (the wallpaper engine is the
/// background), and the window manager composites — only then is the icon
/// window 32-bit with transparent empty places, as on a real MATE desktop
/// with compositing.
///
/// `picture-filename` is emptied: its packaged default is the unexpanded
/// `${prefix}/share/backgrounds/mate/desktop/Stripes.png`, and Caja on a
/// fresh profile retries that path without end — measured on the stand
/// 04.12.2026: ~870 000 `access()` calls in 20 s, one core busy and its memory
/// growing by ~25 MB/s (4.2 GB in five minutes) whatever the window manager.
pub fn settings(kind: &str) -> Vec<(&'static str, &'static str, &'static str)> {
    match kind {
        "mate" => vec![
            ("org.mate.background", "picture-filename", "''"),
            ("org.mate.background", "draw-background", "false"),
            ("org.mate.background", "show-desktop-icons", "true"),
            ("org.mate.Marco.general", "compositing-manager", "true"),
        ],
        _ => Vec::new(),
    }
}

/// `XDG_CURRENT_DESKTOP` of a desktop stand.
pub fn current_desktop(kind: &str) -> &'static str {
    match kind {
        "mate" => "MATE",
        _ => "X-Generic",
    }
}

/// The window manager command of a desktop stand.
pub fn window_manager(kind: &str) -> Vec<&'static str> {
    match kind {
        "mate" => vec!["marco", "--composite", "--no-force-fullscreen"],
        _ => Vec::new(),
    }
}

/// The desktop (file manager) command of a desktop stand.
pub fn desktop_command(kind: &str) -> Vec<&'static str> {
    match kind {
        "mate" => vec!["caja", "-n", "--force-desktop"],
        _ => Vec::new(),
    }
}

/// The data-size limit (`RLIMIT_DATA`) of the stand's desktop process: a
/// file manager that starts leaking dies on the stand instead of taking the
/// machine's memory (it is far above what Caja needs: ~80 MB).
pub const DESKTOP_DATA_LIMIT: u64 = 2 << 30;

/// The executable name whose accessibility application is the desktop.
pub fn desktop_exe(kind: &str) -> &'static str {
    match kind {
        "mate" => "caja",
        _ => "",
    }
}

/// A display manifest (`$XDG_DATA_HOME/waywallen/displays/<name>.toml`): the
/// daemon starts `bin` as the display client of an X11 desktop of `kind`.
/// Its priority is above the built-in backends, so the stand decides which
/// client runs (the released one or a build with a fix).
pub fn display_manifest(bin: &str, kind: &str) -> String {
    format!(
        "[display]\nname = \"x11\"\nbin = {}\nde = [{}]\npriority = 50\nrequires = [\"x11\"]\n",
        toml_string(bin),
        toml_string(kind)
    )
}

/// `display_client = "packaged"` / `--display-client packaged`: the display
/// client is what the installed packages give, as on a person's machine.
pub const PACKAGED: &str = "packaged";

/// The X11 display client of the waywallen-display package (built with its
/// `x11` feature only).
pub const PACKAGED_X11_CLIENT: &str = "/usr/bin/waywallen-x11";

/// `PATH` without the folders of `home` (`~/.local/bin` with a waywallen
/// AppImage, `~/.cargo/bin`): in the packaged mode nothing of the person's own
/// builds stands in for a package.
pub fn packaged_path(path: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    path.split(':')
        .filter(|d| {
            !d.is_empty()
                && (home.is_empty() || !(*d == home || d.starts_with(&format!("{home}/"))))
        })
        .collect::<Vec<_>>()
        .join(":")
}

/// What displays wallpapers on an X11 desktop of a machine with only
/// packages: the waywallen-display package's `waywallen-x11`, else — with the
/// Rexon window on the stand — Rexon's own output (`rexon_host`, its
/// wallpaper host in `--mode waywallen`, which Rexon registers with the
/// daemon on «Apply»). `Ok` — a note for the journal; `Err` — why Wallpaper
/// Engine wallpapers cannot reach the desktop (the run FAILS with it).
pub fn packaged_client(
    x11_client: Option<&str>,
    rexon_host: Option<&str>,
    window: bool,
) -> Result<String, String> {
    const NO_X11: &str = "no X11 display client: waywallen-x11 is not installed (the waywallen-display package is built without its x11 feature)";
    match (x11_client, rexon_host, window) {
        (Some(c), _, _) => Ok(format!("packaged: the daemon's X11 display client is {c}")),
        (None, Some(h), true) => Ok(format!(
            "packaged: {NO_X11}; the only X11 output is Rexon's own ({h} --mode waywallen, registered by Rexon on «Apply»)"
        )),
        (None, None, true) => Err(format!(
            "{NO_X11}, and Rexon's wallpaper host is not installed either — Wallpaper Engine wallpapers cannot reach the desktop"
        )),
        (None, _, false) => Err(format!(
            "{NO_X11} — Wallpaper Engine wallpapers cannot reach the desktop (without Rexon nothing else gives the daemon an output)"
        )),
    }
}

/// The last error the daemon wrote (its log text), for a stand that could not
/// show the wallpaper: the reason is usually there, not in the control plane's
/// answer ("no display registered" while a renderer failed to start).
pub fn last_daemon_error(log: &str) -> Option<String> {
    log.lines()
        .rev()
        .find(|l| {
            l.contains(" ERROR ")
                || l.contains("] ERROR")
                || l.contains(" WARN waywallen::wallframe")
        })
        .map(|l| {
            let l = l.trim();
            let mut end = l.len().min(400);
            while !l.is_char_boundary(end) {
                end -= 1;
            }
            l[..end].to_string()
        })
}

fn toml_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// An empty spot of the desktop: the point nearest to `near` around which
/// (a square of `margin` pixels each way) the icon window is fully
/// transparent — there the person's click lands on "nothing", and the
/// wallpaper under it should get it. `alpha` is the icon window's alpha
/// channel, `width * height` bytes, rows top to bottom. Points are tried on a
/// grid of 4 pixels, by distance, then top to bottom, left to right, so the
/// answer does not depend on the order of the search. `None`: no such spot.
pub fn empty_point(
    alpha: &[u8],
    width: u32,
    height: u32,
    near: (i32, i32),
    margin: i32,
) -> Option<(i32, i32)> {
    let (w, h) = (width as i32, height as i32);
    if alpha.len() < (width as usize) * (height as usize) || w == 0 || h == 0 {
        return None;
    }
    let margin = margin.max(0);
    let at = |x: i32, y: i32| alpha[(y as usize) * (width as usize) + x as usize];
    let clear = |cx: i32, cy: i32| -> bool {
        if cx - margin < 0 || cy - margin < 0 || cx + margin >= w || cy + margin >= h {
            return false;
        }
        (cy - margin..=cy + margin).all(|y| (cx - margin..=cx + margin).all(|x| at(x, y) == 0))
    };
    let mut cand: Vec<(i64, i32, i32)> = Vec::new();
    let mut y = 0;
    while y < h {
        let mut x = 0;
        while x < w {
            let (dx, dy) = ((x - near.0) as i64, (y - near.1) as i64);
            cand.push((dx * dx + dy * dy, y, x));
            x += 4;
        }
        y += 4;
    }
    // The point itself first, when it is on the grid or not.
    if near.0 >= 0 && near.1 >= 0 && near.0 < w && near.1 < h && clear(near.0, near.1) {
        return Some(near);
    }
    cand.sort_unstable();
    cand.into_iter()
        .find(|&(_, y, x)| clear(x, y))
        .map(|(_, y, x)| (x, y))
}

// ─────────────────────────────────────────────────────────────────────────────
// The daemon's control plane: a minimal WebSocket client (RFC 6455) codec
// ─────────────────────────────────────────────────────────────────────────────

/// The client's opening handshake for `ws://127.0.0.1:{port}/`; `key` is the
/// base64 of 16 random bytes.
pub fn handshake_request(port: u16, key: &str) -> String {
    format!(
        "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    )
}

/// The server's answer to the handshake: `Ok` on `101 Switching Protocols`.
pub fn handshake_ok(response: &str) -> Result<(), String> {
    let status = response.lines().next().unwrap_or("").trim();
    if status.starts_with("HTTP/1.1 101") {
        Ok(())
    } else {
        Err(format!("the daemon refused the WebSocket: \"{status}\""))
    }
}

/// A binary frame from the client: FIN, opcode 2, masked with `mask` (a
/// client must mask every frame).
pub fn client_frame(payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut out = vec![0x82];
    let n = payload.len();
    if n < 126 {
        out.push(0x80 | n as u8);
    } else if n <= 0xffff {
        out.push(0x80 | 126);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(n as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

/// One frame from the server.
#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    pub fin: bool,
    pub opcode: u8,
    pub payload: Vec<u8>,
}

/// The first frame of `buf` and the bytes it took; `Ok(None)` — not all of
/// it has arrived yet. Frames larger than `limit` are an error.
pub fn parse_frame(buf: &[u8], limit: usize) -> Result<Option<(Frame, usize)>, String> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let fin = buf[0] & 0x80 != 0;
    let opcode = buf[0] & 0x0f;
    let masked = buf[1] & 0x80 != 0;
    let mut pos = 2;
    let len = match buf[1] & 0x7f {
        126 => {
            if buf.len() < 4 {
                return Ok(None);
            }
            pos = 4;
            u16::from_be_bytes([buf[2], buf[3]]) as u64
        }
        127 => {
            if buf.len() < 10 {
                return Ok(None);
            }
            pos = 10;
            let mut b = [0u8; 8];
            b.copy_from_slice(&buf[2..10]);
            u64::from_be_bytes(b)
        }
        n => n as u64,
    };
    if len > limit as u64 {
        return Err(format!(
            "a frame of {len} bytes from the daemon (limit {limit})"
        ));
    }
    let mask = if masked {
        if buf.len() < pos + 4 {
            return Ok(None);
        }
        let m = [buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]];
        pos += 4;
        Some(m)
    } else {
        None
    };
    let end = pos + len as usize;
    if buf.len() < end {
        return Ok(None);
    }
    let mut payload = buf[pos..end].to_vec();
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i % 4];
        }
    }
    Ok(Some((
        Frame {
            fin,
            opcode,
            payload,
        },
        end,
    )))
}

fn encode(request_id: u64, payload: pb::request::Payload) -> Vec<u8> {
    pb::Request {
        request_id,
        payload: Some(payload),
    }
    .encode_to_vec()
}

/// The daemon looks for the libraries of its source plugins (the Steam
/// folder of the stand HOME for Wallpaper Engine).
pub fn library_auto_detect(request_id: u64) -> Vec<u8> {
    encode(
        request_id,
        pb::request::Payload::LibraryAutoDetect(pb::LibraryAutoDetectRequest {}),
    )
}

/// The daemon rescans its libraries (asynchronously: the answer only acks).
pub fn wallpaper_scan(request_id: u64) -> Vec<u8> {
    encode(
        request_id,
        pb::request::Payload::WallpaperScan(pb::WallpaperScanRequest {}),
    )
}

/// The wallpaper with this source id (a Workshop number) on every display.
pub fn wallpaper_apply(request_id: u64, external_id: &str) -> Vec<u8> {
    encode(
        request_id,
        pb::request::Payload::WallpaperApply(pb::WallpaperApplyRequest {
            wallpaper: Some(pb::wallpaper_apply_request::Wallpaper::ExternalId(
                external_id.to_string(),
            )),
            ..Default::default()
        }),
    )
}

/// What a server frame says about request `request_id`: `None` — another
/// frame (an event, another response); `Some(Ok(..))` — success (for an
/// apply: on how many displays); `Some(Err(..))` — the daemon's message.
pub fn response_of(frame: &[u8], request_id: u64) -> Option<Result<String, String>> {
    let f = pb::ServerFrame::decode(frame).ok()?;
    let pb::server_frame::Kind::Response(r) = f.kind? else {
        return None;
    };
    if r.request_id != request_id {
        return None;
    }
    if r.status != pb::Status::Ok as i32 {
        return Some(Err(if r.message.is_empty() {
            format!("status {}", r.status)
        } else {
            r.message
        }));
    }
    Some(Ok(match r.payload {
        Some(pb::response::Payload::WallpaperApply(a)) => {
            if a.display_ids.is_empty() && !a.deferred {
                return Some(Err("applied to no display yet".into()));
            }
            format!(
                "\"{}\" ({}) on {} display(s){}",
                a.name,
                a.wp_type,
                a.display_ids.len(),
                if a.deferred { ", deferred" } else { "" }
            )
        }
        _ => "ok".into(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_and_what_is_missing() {
        let p = programs("mate");
        assert!(p.contains(&"caja") && p.contains(&"marco") && p.contains(&"Xvfb"));
        let have = |n: &str| n != "caja";
        assert_eq!(missing(&p, &have), vec!["caja".to_string()]);
        assert!(missing(&p, &|_| true).is_empty());
    }

    #[test]
    fn mate_settings_turn_off_the_file_manager_background() {
        let s = settings("mate");
        assert!(s.contains(&("org.mate.background", "draw-background", "false")));
        // Before Caja starts: an empty picture, not the packaged ${prefix} path.
        assert_eq!(s[0], ("org.mate.background", "picture-filename", "''"));
        assert!(s.contains(&("org.mate.Marco.general", "compositing-manager", "true")));
        assert_eq!(current_desktop("mate"), "MATE");
        assert_eq!(window_manager("mate")[1], "--composite");
        assert_eq!(desktop_exe("mate"), "caja");
    }

    #[test]
    fn the_manifest_names_the_client() {
        let m = display_manifest("/home/a b/waywallen-x11", "mate");
        let v: toml::Value = toml::from_str(&m).unwrap();
        assert_eq!(
            v["display"]["bin"].as_str(),
            Some("/home/a b/waywallen-x11")
        );
        assert_eq!(v["display"]["de"][0].as_str(), Some("mate"));
        assert_eq!(v["display"]["requires"][0].as_str(), Some("x11"));
        // A quote in the path stays inside the string.
        let m = display_manifest("/x\"y", "mate");
        let v: toml::Value = toml::from_str(&m).unwrap();
        assert_eq!(v["display"]["bin"].as_str(), Some("/x\"y"));
    }

    fn picture(w: u32, h: u32, opaque: &[(i32, i32, i32, i32)]) -> Vec<u8> {
        let mut a = vec![0u8; (w * h) as usize];
        for &(x0, y0, rw, rh) in opaque {
            for y in y0..y0 + rh {
                for x in x0..x0 + rw {
                    a[(y as u32 * w + x as u32) as usize] = 255;
                }
            }
        }
        a
    }

    #[test]
    fn empty_point_is_the_wanted_one_when_clear() {
        let a = picture(100, 80, &[(0, 0, 20, 20)]);
        assert_eq!(empty_point(&a, 100, 80, (50, 40), 5), Some((50, 40)));
    }

    #[test]
    fn empty_point_moves_off_an_icon_to_the_nearest_clear_spot() {
        // An "icon" (with its label) covers the wanted point.
        let a = picture(100, 80, &[(40, 30, 20, 20)]);
        let (x, y) = empty_point(&a, 100, 80, (50, 40), 3).unwrap();
        // Clear around it, and nearer than the far corners.
        assert!(
            !(37..=63).contains(&x) || !(27..=53).contains(&y),
            "{x},{y}"
        );
        let d = (x - 50).pow(2) + (y - 40).pow(2);
        assert!(d <= 16 * 16, "{x},{y} is too far");
        // The same answer every time.
        assert_eq!(empty_point(&a, 100, 80, (50, 40), 3), Some((x, y)));
    }

    #[test]
    fn empty_point_none_when_everything_is_drawn() {
        let a = vec![255u8; 40 * 30];
        assert_eq!(empty_point(&a, 40, 30, (20, 15), 2), None);
        // Too short a buffer is not read past its end.
        assert_eq!(empty_point(&a[..10], 40, 30, (20, 15), 2), None);
    }

    #[test]
    fn websocket_frames_round_trip() {
        for n in [0usize, 5, 125, 126, 300, 70000] {
            let payload: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
            let f = client_frame(&payload, [1, 2, 3, 4]);
            assert_eq!(f[0], 0x82);
            assert!(f[1] & 0x80 != 0, "a client frame is masked");
            let (frame, used) = parse_frame(&f, 1 << 20).unwrap().unwrap();
            assert_eq!(used, f.len());
            assert_eq!(frame.payload, payload, "{n}");
            assert!(frame.fin);
            assert_eq!(frame.opcode, 2);
            // Not all of it yet.
            assert_eq!(parse_frame(&f[..f.len() - 1], 1 << 20).unwrap(), None);
        }
        // A server frame (not masked), and a frame over the limit.
        let server = [0x82, 3, 9, 8, 7, 0x81];
        let (frame, used) = parse_frame(&server, 100).unwrap().unwrap();
        assert_eq!((frame.payload, used), (vec![9, 8, 7], 5));
        assert!(parse_frame(&[0x82, 126, 0x10, 0], 100).is_err());
    }

    #[test]
    fn packaged_mode_drops_the_home_folders_from_path() {
        assert_eq!(
            packaged_path(
                "/tmp/p/bin:/home/a/.local/bin:/usr/local/bin:/home/a/.cargo/bin:/usr/bin:/home/ab/bin:",
                "/home/a/"
            ),
            "/tmp/p/bin:/usr/local/bin:/usr/bin:/home/ab/bin"
        );
        assert_eq!(packaged_path("/usr/bin", ""), "/usr/bin");
    }

    #[test]
    fn packaged_mode_names_the_missing_x11_client() {
        let ok = packaged_client(Some(PACKAGED_X11_CLIENT), None, false).unwrap();
        assert!(ok.contains("/usr/bin/waywallen-x11"), "{ok}");
        let host = packaged_client(None, Some("/usr/bin/rexon-wallpaper-host"), true).unwrap();
        assert!(
            host.contains("waywallen-x11 is not installed") && host.contains("Rexon's own"),
            "{host}"
        );
        for (host, window) in [
            (None, true),
            (Some("/usr/bin/rexon-wallpaper-host"), false),
            (None, false),
        ] {
            let e = packaged_client(None, host, window).unwrap_err();
            assert!(
                e.contains("waywallen-x11") && e.contains("cannot reach the desktop"),
                "{e}"
            );
        }
    }

    #[test]
    fn the_last_daemon_error_is_found() {
        let log = "2026 INFO waywallen: started\n\
                   2026 ERROR waywallen::api::websocket::wire: request 3 failed: spawn failed: BrowserHost::Init failed\n\
                   2026 INFO waywallen: later\n";
        assert!(last_daemon_error(log)
            .unwrap()
            .contains("BrowserHost::Init failed"));
        assert_eq!(last_daemon_error("all fine\n"), None);
    }

    #[test]
    fn handshake() {
        let r = handshake_request(4711, "dGhlIHNhbXBsZSBub25jZQ==");
        assert!(r.starts_with("GET / HTTP/1.1\r\n"));
        assert!(r.contains("Host: 127.0.0.1:4711\r\n") && r.ends_with("\r\n\r\n"));
        assert!(handshake_ok("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket").is_ok());
        assert!(handshake_ok("HTTP/1.1 400 Bad Request").is_err());
    }

    #[test]
    fn requests_and_their_answers() {
        let req = pb::Request::decode(wallpaper_apply(7, "3999999001").as_slice()).unwrap();
        assert_eq!(req.request_id, 7);
        let Some(pb::request::Payload::WallpaperApply(a)) = req.payload else {
            panic!("not an apply")
        };
        assert_eq!(
            a.wallpaper,
            Some(pb::wallpaper_apply_request::Wallpaper::ExternalId(
                "3999999001".into()
            ))
        );
        assert!(matches!(
            pb::Request::decode(library_auto_detect(1).as_slice())
                .unwrap()
                .payload,
            Some(pb::request::Payload::LibraryAutoDetect(_))
        ));
        assert!(matches!(
            pb::Request::decode(wallpaper_scan(2).as_slice())
                .unwrap()
                .payload,
            Some(pb::request::Payload::WallpaperScan(_))
        ));

        let frame = |id: u64, status: pb::Status, msg: &str, payload| {
            pb::ServerFrame {
                kind: Some(pb::server_frame::Kind::Response(pb::Response {
                    request_id: id,
                    status: status as i32,
                    message: msg.into(),
                    payload,
                    ..Default::default()
                })),
            }
            .encode_to_vec()
        };
        let applied = |ids: Vec<u64>| {
            Some(pb::response::Payload::WallpaperApply(
                pb::WallpaperApplyResponse {
                    name: "click test".into(),
                    wp_type: "web".into(),
                    display_ids: ids,
                    ..Default::default()
                },
            ))
        };
        let ok = frame(7, pb::Status::Ok, "", applied(vec![1]));
        assert_eq!(response_of(&ok, 8), None, "another request's answer");
        assert!(response_of(&ok, 7).unwrap().unwrap().contains("1 display"));
        let none = frame(7, pb::Status::Ok, "", applied(vec![]));
        assert!(response_of(&none, 7).unwrap().is_err());
        let err = frame(7, pb::Status::NotFound, "wallpaper not found", None);
        assert_eq!(
            response_of(&err, 7),
            Some(Err("wallpaper not found".to_string()))
        );
    }
}

//! Helpers shared by the unit tests of several modules.

use std::path::Path;
use std::process::Command;

/// Writes an executable script (a fake tool) without this process ever
/// holding it open for writing.
///
/// A test that writes a script itself and runs it races the other tests: one
/// that forks while the script is open gives its child a copy of the
/// descriptor until the child's exec, and running the script meanwhile fails
/// with ETXTBSY ("Text file busy"). The text goes to a side file; `install`,
/// a child of its own, writes the script and closes it before it exits. A
/// script already there is replaced by a new file, never written in place.
pub(crate) fn write_script(path: &Path, text: &str) {
    let mut side = path.as_os_str().to_owned();
    side.push(".txt");
    let side = Path::new(&side);
    std::fs::write(side, text).unwrap();
    let ok = Command::new("install")
        .args(["-m", "755"])
        .arg(side)
        .arg(path)
        .status()
        .unwrap()
        .success();
    assert!(ok, "install {}", path.display());
    let _ = std::fs::remove_file(side);
}

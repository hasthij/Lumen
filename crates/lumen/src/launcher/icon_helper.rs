//! Shell icons loaded by a short-lived second copy of Lumen.
//!
//! Asking the shell for an icon (a Store app's above all) loads XAML, the Start tile
//! database and shell extensions, and none of them are ever unloaded. A helper process
//! takes that cost and gives it all back when it exits, a few seconds after the last ask.

use std::cell::RefCell;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use super::icons::{self, Pixels};

/// Runs this program as the icon helper.
pub(crate) const HELPER_ARG: &str = "--load-icons";
/// A helper asked for nothing this long exits.
const IDLE_EXIT: Duration = Duration::from_secs(10);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BYTES_PER_PIXEL: usize = 4;

struct Helper {
    child: Child,
    to: ChildStdin,
    from: BufReader<ChildStdout>,
}

impl Helper {
    fn start() -> io::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?).arg(HELPER_ARG).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW).spawn()?;
        match (child.stdin.take(), child.stdout.take()) {
            (Some(to), Some(from)) => Ok(Self { child, to, from: BufReader::new(from) }),
            _ => Err(io::Error::other("the icon helper has no pipes")),
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // It has usually exited already, which is all a failure here can mean.
        let _ = self.child.kill();
    }
}

thread_local! {
    static HELPER: RefCell<Option<Helper>> = const { RefCell::new(None) };
}

/// The icon of `target` at `px` square. Blocking: call where `icons::load` would be.
///
/// # Safety
/// COM must be initialized on the calling thread.
pub unsafe fn load(wic: &IWICImagingFactory, target: &str, px: i32) -> Option<Pixels> {
    match HELPER.with(|h| ask(&mut h.borrow_mut(), target, px)) {
        Ok(pixels) => pixels,
        Err(e) => {
            crate::warn!("icon helper failed, loading here: {e}");
            icons::load(wic, target, px)
        }
    }
}

/// Asks the running helper, starting a new one if there is none or it has since exited.
fn ask(slot: &mut Option<Helper>, target: &str, px: i32) -> io::Result<Option<Pixels>> {
    if let Some(helper) = slot.as_mut() {
        if let Ok(pixels) = exchange(&mut helper.to, &mut helper.from, target, px) {
            return Ok(pixels);
        }
    }
    let helper = slot.insert(Helper::start()?);
    let answer = exchange(&mut helper.to, &mut helper.from, target, px);
    if answer.is_err() {
        *slot = None;
    }
    answer
}

/// One request line out; a length and that many pixel bytes back (0 for no icon).
fn exchange(to: &mut impl Write, from: &mut impl Read, target: &str, px: i32) -> io::Result<Option<Pixels>> {
    to.write_all(format!("{px}\t{target}\n").as_bytes())?;
    to.flush()?;
    let mut len = [0u8; 4];
    from.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len == 0 {
        return Ok(None);
    }
    let side = px.max(0) as usize;
    if len != side * side * BYTES_PER_PIXEL {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{len} bytes for a {px} px icon")));
    }
    let mut data = vec![0; len];
    from.read_exact(&mut data)?;
    Ok(Some(Pixels { w: side as u32, h: side as u32, data }))
}

/// Answers every request line, in order.
fn serve(requests: impl IntoIterator<Item = String>, mut out: impl Write, mut load: impl FnMut(&str, i32) -> Option<Pixels>) -> io::Result<()> {
    for line in requests {
        // A line that can't be read is still answered: the other side is waiting.
        let pixels = line.split_once('\t').and_then(|(px, target)| load(target, px.parse().ok()?));
        let data = pixels.map(|p| p.data).unwrap_or_default();
        out.write_all(&(data.len() as u32).to_le_bytes())?;
        out.write_all(&data)?;
        out.flush()?;
    }
    Ok(())
}

/// The helper's whole life. COM must already be initialized.
pub fn run_helper() -> Result<(), String> {
    let wic: IWICImagingFactory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let requests = std::iter::from_fn(|| rx.recv_timeout(IDLE_EXIT).ok());
    serve(requests, io::stdout().lock(), |target, px| unsafe { icons::load(&wic, target, px) }).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(target: &str, px: i32) -> Option<Pixels> {
        (target != "missing").then(|| Pixels { w: px as u32, h: px as u32, data: vec![target.len() as u8; (px * px * 4) as usize] })
    }

    fn reply(request: &str) -> Vec<u8> {
        let mut out = Vec::new();
        serve([request.to_string()], &mut out, square).unwrap();
        out
    }

    #[test]
    fn an_icon_survives_the_round_trip() {
        let mut sent = Vec::new();
        let answer = reply("2\tabc");
        let pixels = exchange(&mut sent, &mut answer.as_slice(), "abc", 2).unwrap().unwrap();
        assert_eq!(sent, b"2\tabc\n");
        assert_eq!((pixels.w, pixels.h, pixels.data), (2, 2, vec![3; 16]));
    }

    #[test]
    fn a_missing_icon_or_a_bad_line_is_answered_with_nothing() {
        for request in ["2\tmissing", "no tab here", "x\tabc"] {
            assert_eq!(reply(request), 0u32.to_le_bytes());
        }
        let none = exchange(&mut Vec::new(), &mut 0u32.to_le_bytes().as_slice(), "missing", 2).unwrap();
        assert!(none.is_none());
    }

    #[test]
    fn a_dead_or_confused_helper_is_an_error() {
        assert!(exchange(&mut Vec::new(), &mut [].as_slice(), "abc", 2).is_err());
        assert!(exchange(&mut Vec::new(), &mut 5u32.to_le_bytes().as_slice(), "abc", 2).is_err());
    }
}

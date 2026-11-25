mod protocol;
mod session;
mod wire;

use protocol::Version;
use std::{env, io, process::ExitCode};
use unicode_general_category::{get_general_category, GeneralCategory::*};

pub(crate) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn printable(c: char) -> bool {
    c == ' '
        || !matches!(
            get_general_category(c),
            Control
                | Format
                | PrivateUse
                | Surrogate
                | Unassigned
                | LineSeparator
                | ParagraphSeparator
                | SpaceSeparator
        )
}

fn run() -> io::Result<()> {
    let args: Vec<_> = env::args_os()
        .skip(1)
        .take(5)
        .map(|s| {
            s.into_string()
                .map_err(|_| invalid("expected UTF-8 arguments"))
        })
        .collect::<io::Result<_>>()?;
    let [port, release, name, message] = args.as_slice() else {
        return Err(invalid(
            "expected port mc_version username uniqueChatMessage",
        ));
    };
    let version =
        Version::from_release(release).ok_or_else(|| invalid("unsupported Minecraft version"))?;
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|n| *n != 0 && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| invalid("invalid loopback port"))?;
    if !(1..=16).contains(&name.len())
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(invalid("invalid player name"));
    }
    if message.trim().is_empty()
        || message.trim_start().starts_with('/')
        || !message.chars().all(printable)
        || message.encode_utf16().count() > 256
    {
        return Err(invalid(
            "expected a non-command chat token, up to 256 characters",
        ));
    }
    session::run(port, version, name, message)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fake_player: {e}");
            ExitCode::FAILURE
        }
    }
}

//! The main thread owns the protocol state and all socket writes. The two
//! blocking readers feed a bounded queue: stdin remains live even mid-VarInt.
use crate::{
    invalid,
    protocol::{Event, Pose, Version},
    wire::{self, read_varint, send, string, varint},
};
use std::{
    fs::File,
    io::{self, BufReader, Read, Write},
    net::{Ipv4Addr, TcpStream},
    sync::mpsc::{sync_channel, SyncSender},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

enum Input {
    Chat,
    Stop,
    Frame(Vec<u8>),
}
type Tx = SyncSender<io::Result<Input>>;

fn commands(mut input: impl Read, tx: &Tx) -> io::Result<()> {
    let mut line = Vec::with_capacity(5);
    let mut block = [0; 512];
    let mut requested = false;
    loop {
        let n = input.read(&mut block)?;
        if n == 0 {
            return Ok(());
        }
        for &b in &block[..n] {
            if b == b'\n' {
                match line.strip_suffix(b"\r").unwrap_or(&line) {
                    b"quit" => return Ok(()),
                    b"chat" if !requested => {
                        if tx.send(Ok(Input::Chat)).is_err() {
                            return Ok(());
                        }
                        requested = true;
                    }
                    b"chat" => (),
                    _ => return Err(invalid("expected chat or quit")),
                }
                line.clear();
            } else if line.len() == 5 {
                return Err(invalid("overlong stdin command"));
            } else {
                line.push(b);
            }
        }
    }
}

fn offline_uuid(name: &str) -> [u8; 16] {
    let mut uuid = md5::compute(format!("OfflinePlayer:{name}")).0;
    uuid[6] = uuid[6] & 0x0f | 0x30;
    uuid[8] = uuid[8] & 0x3f | 0x80;
    uuid
}

fn marker() -> io::Result<String> {
    let mut random = [0; 12];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let suffix: String = random.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("ready-{suffix}"))
}

fn timestamp_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(PartialEq)]
enum State {
    Login,
    Configuration,
    Play,
}

fn login_packet(
    sock: &mut impl Write,
    id: i32,
    mut body: &[u8],
    version: Version,
    uuid: &[u8; 16],
    name: &str,
) -> io::Result<State> {
    match id {
        0 => return Err(invalid("server rejected login")),
        1 => return Err(invalid("offline server required")),
        2 => {
            if !body.starts_with(uuid) {
                return Err(invalid("unexpected login UUID"));
            }
            let mut profile = &body[16..];
            let len = read_varint(&mut profile)?;
            if len != name.len() as i32 || !profile.starts_with(name.as_bytes()) {
                return Err(invalid("unexpected login name"));
            }
            if version.number() == 763 {
                // Login Success enters Play directly; there is no login acknowledgement.
                // Do not write a Play packet yet: the server may still decode Login.
                return Ok(State::Play);
            }
            send(sock, (3, vec![]))?;
            if version.number() < 775 {
                send(sock, version.settings())?;
            }
            return Ok(State::Configuration);
        }
        3 => return Err(invalid("disable network compression for validation")),
        4 => {
            // Login plugin query: unsupported channel, no response payload.
            let mut reply = vec![];
            varint(&mut reply, read_varint(&mut body)?);
            reply.push(0);
            send(sock, (2, reply))?;
        }
        5 if version.number() >= 766 => {
            // cookie request: no stored cookie
            let mut key = body;
            let len = read_varint(&mut key)?;
            if key.len() != len as usize || key.len() > 32767 {
                return Err(invalid("invalid cookie key"));
            }
            let mut reply = body.to_vec();
            reply.push(0);
            send(sock, (4, reply))?;
        }
        _ => return Err(invalid("unexpected login packet")),
    }
    Ok(State::Login)
}

pub fn run(port: u16, version: Version, name: &str, message: &str) -> io::Result<()> {
    let end = Instant::now() + Duration::from_secs(90);
    let address = (Ipv4Addr::LOCALHOST, port).into();
    let mut sock = TcpStream::connect_timeout(&address, Duration::from_secs(10))?;
    sock.set_nodelay(true)?;
    sock.set_write_timeout(Some(Duration::from_secs(1)))?;
    let uuid = offline_uuid(name);
    let barrier = marker()?;
    let mut handshake = vec![];
    varint(&mut handshake, version.number());
    string(&mut handshake, "127.0.0.1");
    handshake.extend(port.to_be_bytes());
    handshake.push(2);
    send(&mut sock, (0, handshake))?;
    let mut login = vec![];
    string(&mut login, name);
    if version.number() == 763 {
        login.push(1); // Login Start: optional UUID present
    }
    login.extend(uuid);
    send(&mut sock, (0, login))?;

    let (tx, rx) = sync_channel(1);
    let control = tx.clone();
    thread::spawn(move || {
        let result = commands(io::stdin().lock(), &control);
        let _ = control.send(result.map(|_| Input::Stop));
    });
    let mut reader = BufReader::new(sock.try_clone()?);
    thread::spawn(move || loop {
        let frame = wire::read_frame(&mut reader).map(Input::Frame);
        let failed = frame.is_err();
        if tx.send(frame).is_err() || failed {
            break;
        }
    });

    let mut state = State::Login;
    let mut pose = Pose::default();
    let (mut challenged, mut ready, mut requested, mut sent) = (false, false, false, false);
    let mut deadline = end;
    loop {
        let wait = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| invalid("validation-player deadline"))?;
        match rx
            .recv_timeout(wait)
            .map_err(|_| invalid("validation-player deadline"))??
        {
            Input::Stop => return Ok(()),
            Input::Chat => requested = true,
            Input::Frame(data) => {
                let mut body = &data[..];
                let id = read_varint(&mut body)?;
                if id < 0 {
                    return Err(invalid("invalid packet ID"));
                }
                let event = match state {
                    State::Login => {
                        state = login_packet(&mut sock, id, body, version, &uuid, name)?;
                        if state == State::Configuration && version.number() >= 775 {
                            deadline = end.min(Instant::now() + Duration::from_secs(30));
                        }
                        continue;
                    }
                    State::Configuration => version.config(id, body)?,
                    State::Play => version.play_with_pose(id, body, &mut pose)?,
                };
                match event {
                    Event::Ignore => (),
                    Event::Disconnect => {
                        return Err(invalid("server disconnected the validation player"))
                    }
                    Event::Reply(packets) => {
                        for packet in packets {
                            send(&mut sock, packet)?;
                        }
                    }
                    Event::Reconfigure(packet) => {
                        send(&mut sock, packet)?;
                        state = State::Configuration;
                    }
                    Event::Finish(packet) => {
                        send(&mut sock, packet)?;
                        state = State::Play;
                    }
                    Event::Position(packets) => {
                        for packet in packets {
                            send(&mut sock, packet)?;
                        }
                        if !challenged {
                            send(
                                &mut sock,
                                version.command(&format!("tell {name} {barrier}"), timestamp_ms()),
                            )?;
                            challenged = true;
                            if version.number() >= 775 {
                                deadline = end.min(Instant::now() + Duration::from_secs(10));
                            }
                        }
                    }
                    Event::Chat(kind) => {
                        if challenged && !ready && version.matches_echo(kind, body, &uuid, &barrier)
                        {
                            let mut out = io::stdout().lock();
                            writeln!(out, "MCS_PLAYER_READY")?;
                            out.flush()?;
                            ready = true;
                            deadline = end;
                        }
                    }
                }
            }
        }
        if requested && ready && !sent && state == State::Play {
            send(&mut sock, version.chat(message, timestamp_ms()))?;
            sent = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_coalesces_chat_and_accepts_crlf() {
        let (tx, rx) = sync_channel(2);
        commands(&b"chat\r\nchat\nquit\nignored"[..], &tx).unwrap();
        assert!(matches!(rx.try_recv(), Ok(Ok(Input::Chat))));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn controller_bounds_unterminated_lines_and_rejects_unknown_commands() {
        let (tx, _rx) = sync_channel(1);
        assert!(commands(&b"foobar"[..], &tx).is_err());
        assert!(commands(&b"oops\n"[..], &tx).is_err());
    }
}

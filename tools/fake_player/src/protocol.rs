//! The small subset of Java Edition used by an offline validation player.
//! Unknown packets (notably chunks, entities and registry data) are not decoded.
mod component;
mod ids;
#[cfg(test)]
mod tests;
use self::ids::*;
use crate::{
    invalid,
    wire::{read_varint, string, varint},
};
use std::io;

pub type Packet = (i32, Vec<u8>);
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ChatKind {
    Profileless,
    Player,
    System,
}
#[derive(Debug, PartialEq)]
pub enum Event {
    Ignore,
    Reply(Vec<Packet>),
    Finish(Packet),
    Position(Vec<Packet>),
    Disconnect,
    Reconfigure(Packet),
    Chat(ChatKind),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Version(i32);
#[derive(Default)]
pub struct Pose {
    xyz: [f64; 3],
    angles: [f32; 2],
}

fn take<'a>(data: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
    let (head, tail) = data
        .split_at_checked(n)
        .ok_or_else(|| invalid("short packet field"))?;
    *data = tail;
    Ok(head)
}
fn field<const N: usize>(data: &mut &[u8]) -> io::Result<[u8; N]> {
    Ok(take(data, N)?.try_into().unwrap())
}
fn end(data: &[u8]) -> io::Result<()> {
    if data.is_empty() {
        Ok(())
    } else {
        Err(invalid("unexpected packet suffix"))
    }
}
fn read_string<'a>(data: &mut &'a [u8], max: usize) -> io::Result<&'a [u8]> {
    let n = read_varint(data)? as usize;
    if n > max {
        return Err(invalid("oversized string"));
    }
    take(data, n)
}
fn reply(id: i32, data: Vec<u8>) -> Event {
    Event::Reply(vec![(id, data)])
}
fn echo(id: i32, data: &[u8], n: usize) -> io::Result<Event> {
    if data.len() != n {
        return Err(invalid("invalid ping or keepalive length"));
    }
    Ok(reply(id, data.to_vec()))
}
/// The probe never stores cookies or follows a transfer to another host.
fn no_cookie(id: i32, mut data: &[u8]) -> io::Result<Event> {
    let key = read_string(&mut data, 32767)?;
    end(data)?;
    let key = std::str::from_utf8(key).map_err(|_| invalid("invalid cookie key"))?;
    let mut out = vec![];
    string(&mut out, key);
    out.push(0);
    Ok(reply(id, out))
}
impl Version {
    pub fn from_release(s: &str) -> Option<Self> {
        Some(Self(match s {
            "1.20" | "1.20.1" => 763,
            "1.20.2" => 764,
            "1.20.3" | "1.20.4" => 765,
            "1.20.5" | "1.20.6" => 766,
            "1.21" | "1.21.1" => 767,
            "1.21.2" | "1.21.3" => 768,
            "1.21.4" => 769,
            "1.21.5" => 770,
            "1.21.6" => 771,
            "1.21.7" | "1.21.8" => 772,
            "1.21.9" | "1.21.10" => 773,
            "1.21.11" => 774,
            "26.1" | "26.1.1" | "26.1.2" => 775,
            "26.2" => 776,
            "26.3" => 777,
            _ => return None,
        }))
    }
    pub fn number(self) -> i32 {
        self.0
    }
    fn index(self) -> usize {
        (self.0 - 763) as usize
    }
    pub fn settings(self) -> Packet {
        let mut out = vec![];
        string(&mut out, "en_us");
        // View distance, full chat, colors, skin parts, right hand, unfiltered, unlisted.
        out.extend([2, 0, 1, 0x7f, 1, 0, 0]);
        if self.0 >= 768 {
            out.push(2);
        } // minimal particles
        (if self.0 == 763 { 0x08 } else { 0 }, out)
    }
    fn decline_pack(self, id: i32, mut data: &[u8]) -> io::Result<Event> {
        // Do not fetch pack URLs. From 1.20.3, statuses identify the pack by UUID.
        let mut out = vec![];
        if self.0 >= 765 {
            out.extend_from_slice(take(&mut data, 16)?);
        }
        out.push(1); // DECLINED
        Ok(reply(id, out))
    }
    pub fn config(self, id: i32, data: &[u8]) -> io::Result<Event> {
        if self.0 == 763 {
            return Err(invalid("configuration does not exist on protocol 763"));
        }
        let i = self.index();
        if id < 0 {
            return Err(invalid("negative packet ID"));
        }
        let shift = i32::from(self.0 >= 766); // insertion of cookie_request at 0
        if id == 1 + shift {
            Ok(Event::Disconnect)
        } else if id == 2 + shift {
            end(data)?;
            Ok(Event::Finish((id, vec![])))
        } else if id == 3 + shift {
            echo(id, data, 8)
        } else if id == 4 + shift {
            echo(id, data, 4)
        } else if id == CFG_CB_SELECT_KNOWN_PACKS[i] {
            Ok(reply(7, vec![0]))
        } else if shift == 1 && id == 0 {
            no_cookie(1, data)
        } else if id == CFG_CB_ADD_RESOURCE_PACK[i] {
            self.decline_pack(5 + shift, data)
        } else if id == CFG_CB_CODE_OF_CONDUCT[i] {
            Err(invalid("server requires acceptance of code of conduct"))
        } else if id == CFG_CB_TRANSFER[i] {
            Err(invalid("server transfers are not supported"))
        } else {
            Ok(Event::Ignore)
        }
    }
    pub fn chat(self, text: &str, timestamp_ms: i64) -> Packet {
        let mut body = vec![];
        string(&mut body, text);
        self.unsigned_fields(&mut body, timestamp_ms);
        if self.0 >= 770 {
            body.push(0);
        } // no last-seen checksum (offline)
        (SB_CHAT_MESSAGE[self.index()], body)
    }
    fn unsigned_fields(self, out: &mut Vec<u8>, timestamp_ms: i64) {
        out.extend(timestamp_ms.to_be_bytes());
        out.extend([0; 13]); // salt(8), absent signature/empty arguments, offset, 20 ack bits
    }
    pub fn command(self, text: &str, timestamp_ms: i64) -> Packet {
        let mut body = vec![];
        string(&mut body, text);
        if self.0 < 766 {
            self.unsigned_fields(&mut body, timestamp_ms);
        }
        (SB_CHAT_COMMAND[self.index()], body)
    }
    fn position(self, mut data: &[u8], pose: &mut Pose) -> io::Result<Event> {
        let mut ack = vec![];
        if self.0 < 768 {
            take(&mut data, 33)?; // xyz, yaw/pitch, relative flags
            varint(&mut ack, read_varint(&mut data)?);
        } else {
            varint(&mut ack, read_varint(&mut data)?);
            let mut xyz = [0.; 3];
            for n in &mut xyz {
                *n = f64::from_be_bytes(field(&mut data)?);
            }
            take(&mut data, 24)?; // delta movement
            let mut angles = [0.; 2];
            for n in &mut angles {
                *n = f32::from_be_bytes(field(&mut data)?);
            }
            let flags = u32::from_be_bytes(field(&mut data)?);
            if self.0 >= 777 {
                for (i, n) in xyz.iter_mut().enumerate() {
                    if flags & (1 << i) != 0 {
                        *n += pose.xyz[i];
                    }
                    ack.extend(n.to_be_bytes());
                }
                for (i, n) in angles.iter_mut().enumerate() {
                    if flags & (8 << i) != 0 {
                        *n += pose.angles[i];
                    }
                    ack.extend(n.to_be_bytes());
                }
                *pose = Pose { xyz, angles };
            }
        }
        end(data)?;
        let mut packets = vec![(0, ack)];
        let loaded = SB_PLAYER_LOADED[self.index()];
        if loaded >= 0 {
            packets.push((loaded, vec![]));
        }
        Ok(Event::Position(packets))
    }
    pub fn play_with_pose(self, id: i32, mut data: &[u8], pose: &mut Pose) -> io::Result<Event> {
        let i = self.index();
        if id < 0 {
            return Err(invalid("negative packet ID"));
        }
        if self.0 == 763 && id == 0x28 {
            // Join Game: the server has installed its Play handler. Client Information
            // sent immediately on Login Success can race that transition on 1.20.1.
            return Ok(Event::Reply(vec![self.settings()]));
        }
        if id == CB_POSITION[i] {
            return self.position(data, pose);
        }
        if id == CB_KEEP_ALIVE[i] {
            return echo(SB_KEEP_ALIVE[i], data, 8);
        }
        if id == CB_PING[i] {
            return echo(SB_PONG[i], data, 4);
        }
        if id == CB_KICK_DISCONNECT[i] {
            return Ok(Event::Disconnect);
        }
        if id == CB_CHUNK_BATCH_FINISHED[i] {
            read_varint(&mut data)?;
            end(data)?;
            return Ok(reply(
                SB_CHUNK_BATCH_RECEIVED[i],
                1f32.to_be_bytes().to_vec(),
            ));
        }
        if id == CB_UPDATE_HEALTH[i] {
            let health = f32::from_be_bytes(field(&mut data)?);
            read_varint(&mut data)?;
            take(&mut data, 4)?;
            end(data)?;
            if health <= 0.0 {
                return Ok(reply(SB_CLIENT_COMMAND[i], vec![0]));
            }
        }
        if id == CB_START_CONFIGURATION[i] {
            end(data)?;
            return Ok(Event::Reconfigure((
                SB_CONFIGURATION_ACKNOWLEDGED[i],
                vec![],
            )));
        }
        if id == CB_COOKIE_REQUEST[i] {
            return no_cookie(SB_COOKIE_RESPONSE[i], data);
        }
        if id == CB_ADD_RESOURCE_PACK[i] {
            return self.decline_pack(SB_RESOURCE_PACK_RECEIVE[i], data);
        }
        if id == CB_TRANSFER[i] {
            return Err(invalid("server transfers are not supported"));
        }
        Ok(if id == CB_PROFILELESS_CHAT[i] {
            Event::Chat(ChatKind::Profileless)
        } else if id == CB_PLAYER_CHAT[i] {
            Event::Chat(ChatKind::Player)
        } else if id == CB_SYSTEM_CHAT[i] {
            Event::Chat(ChatKind::System)
        } else {
            Event::Ignore
        })
    }
    pub fn matches_echo(
        self,
        kind: ChatKind,
        mut data: &[u8],
        uuid: &[u8; 16],
        marker: &str,
    ) -> bool {
        if marker.is_empty() {
            return false;
        }
        match kind {
            ChatKind::Player => (|| -> io::Result<bool> {
                if self.0 >= 770 {
                    read_varint(&mut data)?;
                } // global index
                if take(&mut data, 16)? != uuid {
                    return Ok(false);
                }
                read_varint(&mut data)?;
                match field(&mut data)? {
                    [0] => (),
                    [1] => {
                        take(&mut data, 256)?;
                    }
                    _ => return Ok(false),
                }
                Ok(read_string(&mut data, 1024)? == marker.as_bytes())
            })()
            .unwrap_or(false),
            // Both JSON and network NBT preserve the readiness marker as ASCII.
            ChatKind::Profileless => component::message(self, data).is_ok_and(|message| {
                message
                    .windows(marker.len())
                    .any(|s| s == marker.as_bytes())
            }),
            ChatKind::System => false,
        }
    }
}

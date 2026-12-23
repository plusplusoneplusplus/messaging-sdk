//! The server's end of MTProto: frames, encryption and message numbers. The
//! key is agreed beforehand; see `crate::session::start`.

use flate2::read::GzDecoder;
use grammers_crypto::{aes, AuthKey};
use grammers_tl_types::{Cursor, Deserializable, Serializable};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

const CONTAINER: u32 = 0x73f1f8dc;
const GZIPPED: u32 = 0x3072cfa1;
const RPC_RESULT: u32 = 0xf35c6d01;

fn sha(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    parts.iter().for_each(|part| hash.update(part));
    hash.finalize().into()
}

/// `x` is 0 for what the client wrote and 8 for what the server did.
fn cipher(key: &[u8; 256], message_key: &[u8], x: usize) -> ([u8; 32], [u8; 32]) {
    let a = sha(&[message_key, &key[x..x + 36]]);
    let b = sha(&[&key[40 + x..40 + x + 36], message_key]);
    let join = |a: &[u8; 32], b: &[u8; 32]| {
        let joined = [&a[..8], &b[8..24], &a[24..]].concat();
        joined.try_into().expect("32 bytes")
    };
    (join(&a, &b), join(&b, &a))
}

fn number(bytes: &[u8]) -> i64 {
    i64::from_le_bytes(bytes.try_into().expect("8 bytes"))
}

pub(super) fn constructor(body: &[u8]) -> u32 {
    u32::from_le_bytes(body[..4].try_into().expect("4 bytes"))
}

/// `None` when the client hung up.
pub(super) async fn read_frame(stream: &mut OwnedReadHalf) -> Option<Vec<u8>> {
    let length = stream.read_u32_le().await.ok()? as usize;
    let mut frame = vec![0; length - 4];
    stream.read_exact(&mut frame).await.ok()?;
    let checksum = frame.split_off(frame.len() - 4);
    let mut crc = crc32fast::Hasher::new();
    crc.update(&(length as u32).to_le_bytes());
    crc.update(&frame);
    assert_eq!(crc.finalize().to_le_bytes(), checksum[..], "a damaged frame");
    // After its sequence number.
    Some(frame.split_off(4))
}

pub(super) struct Link {
    key: [u8; 256],
    session: i64,
    frames: u32,
    replies: i32,
    last_id: i64,
}

impl Link {
    pub(super) fn new(key: [u8; 256]) -> Self {
        Self { key, session: 0, frames: 0, replies: 0, last_id: 0 }
    }

    /// The requests in a packet, each with its message id.
    pub(super) fn open(&mut self, mut packet: Vec<u8>) -> Vec<(i64, Vec<u8>)> {
        assert_eq!(packet[..8], AuthKey::from_bytes(self.key).key_id(), "an unknown key");
        let message_key = packet[8..24].to_vec();
        let (key, iv) = cipher(&self.key, &message_key, 0);
        let plain = &mut packet[24..];
        aes::ige_decrypt(plain, &key, &iv);
        assert_eq!(sha(&[&self.key[88..120], plain])[8..24], message_key, "a forged packet");
        self.session = number(&plain[8..16]);
        let mut out = vec![];
        unpack(&plain[16..], &mut out);
        out
    }

    /// Encrypts one message. Answers and updates are numbered alike.
    fn seal(&mut self, body: &[u8]) -> Vec<u8> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("after 1970");
        let id = ((now.as_secs() as i64) << 32) | i64::from(now.subsec_nanos() & !3) | 1;
        self.last_id = id.max(self.last_id + 4);
        let sequence = self.replies * 2 + 1;
        self.replies += 1;
        let mut plain = [
            1i64.to_le_bytes().as_slice(),
            &self.session.to_le_bytes(),
            &self.last_id.to_le_bytes(),
            &sequence.to_le_bytes(),
            &(body.len() as i32).to_le_bytes(),
            body,
        ]
        .concat();
        plain.resize(plain.len() + 16 + (16 - plain.len() % 16) % 16, 0);
        let message_key = sha(&[&self.key[96..128], &plain])[8..24].to_vec();
        let (key, iv) = cipher(&self.key, &message_key, 8);
        aes::ige_encrypt(&mut plain, &key, &iv);
        let id = AuthKey::from_bytes(self.key).key_id();
        [id.as_slice(), &message_key, &plain].concat()
    }

    pub(super) async fn write(&mut self, stream: &mut OwnedWriteHalf, body: &[u8]) -> bool {
        let packet = self.seal(body);
        let mut frame = ((packet.len() + 12) as u32).to_le_bytes().to_vec();
        frame.extend(self.frames.to_le_bytes());
        frame.extend(packet);
        frame.extend(crc32fast::hash(&frame).to_le_bytes());
        self.frames += 1;
        stream.write_all(&frame).await.is_ok()
    }
}

/// The answer to the request with this message id.
pub(super) fn answer(request: i64, body: &[u8]) -> Vec<u8> {
    [RPC_RESULT.to_le_bytes().as_slice(), &request.to_le_bytes(), body].concat()
}

/// One message (id, sequence, length, body), or the ones in its container.
fn unpack(message: &[u8], out: &mut Vec<(i64, Vec<u8>)>) {
    let length = i32::from_le_bytes(message[12..16].try_into().expect("4 bytes")) as usize;
    let (id, mut body) = (number(&message[..8]), message[16..16 + length].to_vec());
    if constructor(&body) == CONTAINER {
        let mut rest = &body[8..];
        while !rest.is_empty() {
            unpack(rest, out);
            let length = i32::from_le_bytes(rest[12..16].try_into().expect("4 bytes")) as usize;
            rest = &rest[16 + length..];
        }
        return;
    }
    if constructor(&body) == GZIPPED {
        let packed = Vec::<u8>::from_bytes(&body[4..]).expect("packed bytes");
        body.clear();
        GzDecoder::new(packed.as_slice()).read_to_end(&mut body).expect("gzip");
    }
    out.push((id, body));
}

/// A value whose optional fields are absent: `start` holds the fields up to
/// the last one that zeros can't stand for.
pub(super) fn blank<T: Deserializable>(start: &[Vec<u8>]) -> T {
    let mut bytes = start.concat();
    bytes.resize(bytes.len() + 256, 0);
    T::deserialize(&mut Cursor::from_slice(&bytes)).expect("a blank value")
}

pub(super) fn bytes(value: impl Serializable) -> Vec<u8> {
    value.to_bytes()
}

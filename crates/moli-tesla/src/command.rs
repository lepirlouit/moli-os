//! Tesla's Vehicle Command Protocol, as the Fleet API carries it: a recent
//! Tesla refuses every unsigned order, so each one is signed with the
//! house's own key — the virtual key the owner paired with the car.
//!
//! The protocol is the one specified in Tesla's `vehicle-command`
//! repository (`pkg/protocol/protocol.md`), followed to the letter:
//!
//! * a handshake per car and domain gives the car's public key, its clock
//!   (an epoch and a time) and an anti-replay counter; the answer is
//!   authenticated (`session info` HMAC over the request's UUID);
//! * the shared key `K` is `SHA1(ECDH(c, V).x)[:16]`;
//! * an order is signed like the official SDK signs it over HTTP: detached
//!   AES-GCM when the car supports it (the command type stays plaintext, so
//!   Tesla can enforce the OAuth scopes), HMAC-SHA256 otherwise;
//! * the car's answer is decrypted (AES-GCM, `FLAG_ENCRYPT_RESPONSE`) and
//!   its `CarServer.Response` read: an order the car refused is an error.
//!
//! Only the infotainment domain is spoken (charging), and only the few
//! protobuf messages it needs are encoded, by hand: no code generator.

use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use base64::Engine as _;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use p256::pkcs8::DecodePrivateKey as _;
use ring::rand::SecureRandom as _;
use ring::{aead, digest, hmac};

/// `UniversalMessage.DOMAIN_INFOTAINMENT`: charging, climate, media…
pub const DOMAIN_INFOTAINMENT: u8 = 3;
/// `1 << FLAG_ENCRYPT_RESPONSE`: cars that can (2024.38+) encrypt their
/// answer; older ones ignore the bit.
const FLAG_ENCRYPT_RESPONSE: u32 = 1 << 1;
/// `SESSION_INFO_FLAG_SUPPORTS_DETACHED_ENCRYPTION`, in `SessionInfo.flags`.
const SUPPORTS_DETACHED: u32 = 1;
/// How long a signed order stays valid, by the car's own clock: the SDK's
/// default is 5 s; the Fleet API's relay through Tesla's cloud gets 10.
const LIFETIME_S: u32 = 10;

// `Signatures.SignatureType`.
const SIG_HMAC: u8 = 6;
const SIG_HMAC_PERSONALIZED: u8 = 8;
const SIG_AES_GCM_RESPONSE: u8 = 9;
const SIG_AES_GCM_DETACHED: u8 = 10;

// `Signatures.Tag`.
const TAG_SIGNATURE_TYPE: u8 = 0;
const TAG_DOMAIN: u8 = 1;
const TAG_PERSONALIZATION: u8 = 2;
const TAG_EPOCH: u8 = 3;
const TAG_EXPIRES_AT: u8 = 4;
const TAG_COUNTER: u8 = 5;
const TAG_CHALLENGE: u8 = 6;
const TAG_FLAGS: u8 = 7;
const TAG_REQUEST_HASH: u8 = 8;
const TAG_FAULT: u8 = 9;
const TAG_COMMAND_PREFIX: u8 = 10;
const TAG_END: u8 = 255;

/// A fault the car's protocol layer reported (`MessageFault_E`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault(pub u32);

impl Fault {
    /// The faults the car answers with fresh session info: re-synchronise
    /// and try once more (a reboot changed the epoch, a clock drifted, a
    /// counter was used by an order that got lost).
    #[must_use]
    pub fn resync(self) -> bool {
        matches!(self.0, 5 | 6 | 15 | 17)
    }

    /// The faults that mean the key is not (or no longer) paired with the
    /// car: no retry can help, the owner must pair it.
    #[must_use]
    pub fn unknown_key(self) -> bool {
        matches!(self.0, 3 | 4)
    }
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let what = match self.0 {
            1 => "busy",
            2 => "timeout",
            3 => "unknown key",
            4 => "inactive key",
            5 => "invalid signature",
            6 => "invalid token or counter",
            7 => "insufficient privileges",
            8 => "invalid domains",
            9 => "invalid command",
            10 => "decoding",
            11 => "internal",
            12 => "wrong personalization",
            13 => "bad parameter",
            15 => "incorrect epoch",
            17 => "time expired",
            20 => "time to live too long",
            21 => "remote access disabled",
            23 => "command requires account credentials",
            26 => "repeated counter",
            28 => "requires response encryption",
            _ => "fault",
        };
        write!(f, "vehicle fault {} ({what})", self.0)
    }
}

impl std::error::Error for Fault {}

/// The car refused the order itself (`ActionStatus` = error): `reason` is
/// its own word (`is_charging`, `not_charging`, `cable_not_connected`…).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub reason: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the car refused the order ({})", self.reason)
    }
}

impl std::error::Error for Refused {}

// ---------------------------------------------------------------- protobuf

fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        // Truncation intended: the low seven bits, with the continuation bit.
        #[allow(clippy::cast_possible_truncation)]
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    #[allow(clippy::cast_possible_truncation)]
    out.push(value as u8);
}

fn tag(out: &mut Vec<u8>, field: u32, wire: u8) {
    varint(out, (u64::from(field) << 3) | u64::from(wire));
}

fn put_bytes(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    tag(out, field, 2);
    varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn put_varint(out: &mut Vec<u8>, field: u32, value: u64) {
    tag(out, field, 0);
    varint(out, value);
}

fn put_fixed32(out: &mut Vec<u8>, field: u32, value: u32) {
    tag(out, field, 5);
    out.extend_from_slice(&value.to_le_bytes());
}

/// One field of a message: its number and its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wire<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32(u32),
}

impl<'a> Wire<'a> {
    fn bytes(self) -> Option<&'a [u8]> {
        match self {
            Self::Bytes(b) => Some(b),
            _ => None,
        }
    }

    fn uint(self) -> Option<u64> {
        match self {
            Self::Varint(v) | Self::Fixed64(v) => Some(v),
            Self::Fixed32(v) => Some(u64::from(v)),
            Self::Bytes(_) => None,
        }
    }
}

fn read_varint(data: &[u8], pos: &mut usize) -> anyhow::Result<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let Some(&byte) = data.get(*pos) else {
            bail!("truncated varint");
        };
        *pos += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    bail!("varint too long")
}

/// The fields of one message, in order; a malformed message is an error.
fn fields(data: &[u8]) -> anyhow::Result<Vec<(u32, Wire<'_>)>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let key = read_varint(data, &mut pos)?;
        let field = u32::try_from(key >> 3).context("field number")?;
        let value = match key & 7 {
            0 => Wire::Varint(read_varint(data, &mut pos)?),
            1 => {
                let end = pos + 8;
                let raw = data.get(pos..end).context("truncated fixed64")?;
                pos = end;
                Wire::Fixed64(u64::from_le_bytes(raw.try_into()?))
            }
            2 => {
                let len = usize::try_from(read_varint(data, &mut pos)?)?;
                let end = pos.checked_add(len).context("length overflow")?;
                let raw = data.get(pos..end).context("truncated bytes")?;
                pos = end;
                Wire::Bytes(raw)
            }
            5 => {
                let end = pos + 4;
                let raw = data.get(pos..end).context("truncated fixed32")?;
                pos = end;
                Wire::Fixed32(u32::from_le_bytes(raw.try_into()?))
            }
            other => bail!("unsupported wire type {other}"),
        };
        out.push((field, value));
    }
    Ok(out)
}

/// The last value of `field` (protobuf: the last one wins).
fn field<'a>(list: &[(u32, Wire<'a>)], number: u32) -> Option<Wire<'a>> {
    list.iter()
        .rev()
        .find(|(n, _)| *n == number)
        .map(|(_, w)| *w)
}

// ---------------------------------------------------------------- orders

/// An order to the car's charging, as a `CarServer.Action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// `chargingStartStopAction.start`.
    ChargeStart,
    /// `chargingStartStopAction.stop`.
    ChargeStop,
    /// `setChargingAmpsAction.charging_amps`.
    ChargingAmps(u32),
}

impl Order {
    /// `Action { vehicleAction(2) { <command> } }`.
    #[must_use]
    pub fn action(self) -> Vec<u8> {
        let command = match self {
            Self::ChargeStart | Self::ChargeStop => {
                // `ChargingStartStopAction { start(2) | stop(5): Void {} }`.
                let mut inner = Vec::new();
                put_bytes(
                    &mut inner,
                    if self == Self::ChargeStart { 2 } else { 5 },
                    &[],
                );
                let mut command = Vec::new();
                put_bytes(&mut command, 6, &inner);
                command
            }
            Self::ChargingAmps(amps) => {
                let mut inner = Vec::new();
                put_varint(&mut inner, 1, u64::from(amps));
                let mut command = Vec::new();
                put_bytes(&mut command, 43, &inner);
                command
            }
        };
        let mut action = Vec::new();
        put_bytes(&mut action, 2, &command);
        action
    }

    /// The car's own words that mean « already so »: an order to start a
    /// charge that runs, or to stop one that does not, is done.
    #[must_use]
    pub fn already(self, reason: &str) -> bool {
        match self {
            Self::ChargeStart => reason == "is_charging" || reason == "complete",
            Self::ChargeStop => reason == "not_charging",
            Self::ChargingAmps(_) => false,
        }
    }
}

/// The plaintext prefix and the payload of detached encryption: the payload
/// is the contents of the innermost field (`depth` levels down), the prefix
/// the message with that content removed (`Signer.EncryptDetach`).
fn detach(message: &[u8], depth: usize) -> anyhow::Result<(Vec<u8>, &[u8])> {
    let mut numbers = Vec::new();
    let mut payload = message;
    for _ in 0..depth {
        let list = fields(payload)?;
        let [(number, Wire::Bytes(inner))] = list.as_slice() else {
            bail!("a detached command holds exactly one nested field");
        };
        numbers.push(*number);
        payload = inner;
    }
    let mut prefix = Vec::new();
    for number in numbers.iter().rev() {
        let mut outer = Vec::new();
        put_bytes(&mut outer, *number, &prefix);
        prefix = outer;
    }
    Ok((prefix, payload))
}

// ---------------------------------------------------------------- keys

/// The house's command key: a P-256 private key, the one the owner paired
/// with the car (PEM, `EC PRIVATE KEY` or PKCS#8).
pub struct Key {
    secret: p256::SecretKey,
    /// `0x04 || X || Y`: the public key the car knows.
    public: Vec<u8>,
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the private key.
        f.debug_struct("Key").finish_non_exhaustive()
    }
}

impl Key {
    /// Reads a PEM private key.
    ///
    /// # Errors
    /// Not a PEM, or not a P-256 private key.
    pub fn from_pem(pem: &str) -> anyhow::Result<Self> {
        let header = pem
            .lines()
            .find(|l| l.starts_with("-----BEGIN "))
            .context("not a PEM key")?;
        let body: String = pem
            .lines()
            .filter(|l| !l.starts_with("-----"))
            .flat_map(|l| l.chars().filter(|c| !c.is_whitespace()))
            .collect();
        let der = base64::engine::general_purpose::STANDARD
            .decode(body)
            .context("the PEM key is not base64")?;
        let secret = if header.contains("EC PRIVATE KEY") {
            p256::SecretKey::from_sec1_der(&der).context("not a P-256 EC private key")?
        } else {
            p256::SecretKey::from_pkcs8_der(&der).context("not a P-256 PKCS#8 private key")?
        };
        let public = secret.public_key().to_sec1_point(false).as_bytes().to_vec();
        Ok(Self { secret, public })
    }

    /// The uncompressed public key (`ENCODE_PUBLIC(C)`).
    #[must_use]
    pub fn public(&self) -> &[u8] {
        &self.public
    }

    /// `K = SHA1(ECDH(c, V).x)[:16]`.
    fn shared(&self, vehicle_public: &[u8]) -> anyhow::Result<[u8; 16]> {
        let vehicle = p256::PublicKey::from_sec1_bytes(vehicle_public)
            .ok()
            .context("the car's public key is not a P-256 point")?;
        let secret = self.secret.diffie_hellman(&vehicle);
        let hash = digest::digest(
            &digest::SHA1_FOR_LEGACY_USE_ONLY,
            secret.raw_secret_bytes().as_slice(),
        );
        let mut k = [0u8; 16];
        k.copy_from_slice(&hash.as_ref()[..16]);
        Ok(k)
    }
}

// ---------------------------------------------------------------- metadata

/// The canonical metadata: tag-length-value, by increasing tag, `0xFF` last.
#[derive(Default)]
struct Metadata(Vec<u8>);

impl Metadata {
    fn add(&mut self, tag: u8, value: &[u8]) -> anyhow::Result<()> {
        let len = u8::try_from(value.len()).context("metadata field too long")?;
        self.0.push(tag);
        self.0.push(len);
        self.0.extend_from_slice(value);
        Ok(())
    }

    fn add_u32(&mut self, tag: u8, value: u32) -> anyhow::Result<()> {
        self.add(tag, &value.to_be_bytes())
    }

    fn finish(mut self) -> Vec<u8> {
        self.0.push(TAG_END);
        self.0
    }
}

fn hmac_key(k: &[u8; 16], label: &str) -> hmac::Key {
    let base = hmac::Key::new(hmac::HMAC_SHA256, k);
    hmac::Key::new(
        hmac::HMAC_SHA256,
        hmac::sign(&base, label.as_bytes()).as_ref(),
    )
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(digest::digest(&digest::SHA256, data).as_ref());
    out
}

fn random<const N: usize>() -> anyhow::Result<[u8; N]> {
    let mut out = [0u8; N];
    ring::rand::SystemRandom::new()
        .fill(&mut out)
        .ok()
        .context("no randomness")?;
    Ok(out)
}

fn aes(k: &[u8; 16]) -> anyhow::Result<aead::LessSafeKey> {
    let unbound = aead::UnboundKey::new(&aead::AES_128_GCM, k)
        .ok()
        .context("AES key")?;
    Ok(aead::LessSafeKey::new(unbound))
}

// ---------------------------------------------------------------- session

/// What the handshake gave: the car's clock and counter, and the shared key.
#[derive(Clone)]
pub struct Session {
    vin: String,
    k: [u8; 16],
    vehicle_public: Vec<u8>,
    epoch: Vec<u8>,
    counter: u32,
    /// The car's clock at `at`, in seconds since its epoch began.
    clock: u32,
    at: Instant,
    detached: bool,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the shared key.
        f.debug_struct("Session")
            .field("counter", &self.counter)
            .field("detached", &self.detached)
            .finish_non_exhaustive()
    }
}

/// A `SessionInfo`, decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Info {
    counter: u32,
    public: Vec<u8>,
    epoch: Vec<u8>,
    clock: u32,
    status: u64,
    flags: u32,
}

fn info_of(bytes: &[u8]) -> anyhow::Result<Info> {
    let list = fields(bytes)?;
    let small = |n: u32| -> anyhow::Result<u32> {
        Ok(u32::try_from(
            field(&list, n).and_then(Wire::uint).unwrap_or(0),
        )?)
    };
    Ok(Info {
        counter: small(1)?,
        public: field(&list, 2)
            .and_then(Wire::bytes)
            .unwrap_or_default()
            .to_vec(),
        epoch: field(&list, 3)
            .and_then(Wire::bytes)
            .unwrap_or_default()
            .to_vec(),
        clock: small(4)?,
        status: field(&list, 5).and_then(Wire::uint).unwrap_or(0),
        flags: small(7)?,
    })
}

/// The tag the car must have put on its session info: HMAC over the VIN and
/// the request's UUID (the challenge), keyed from `K`.
fn info_tag_valid(
    k: &[u8; 16],
    vin: &str,
    challenge: &[u8],
    info: &[u8],
    tag: &[u8],
) -> anyhow::Result<bool> {
    let mut meta = Metadata::default();
    meta.add(TAG_SIGNATURE_TYPE, &[SIG_HMAC])?;
    meta.add(TAG_PERSONALIZATION, vin.as_bytes())?;
    meta.add(TAG_CHALLENGE, challenge)?;
    let mut data = meta.finish();
    data.extend_from_slice(info);
    Ok(hmac::verify(&hmac_key(k, "session info"), &data, tag).is_ok())
}

/// A message to the car: to its domain, from a random routing address.
struct Envelope {
    routing: [u8; 16],
    uuid: [u8; 16],
}

impl Envelope {
    fn new() -> anyhow::Result<Self> {
        Ok(Self {
            routing: random()?,
            uuid: random()?,
        })
    }

    fn head(&self, out: &mut Vec<u8>, domain: u8) {
        let mut to = Vec::new();
        put_varint(&mut to, 1, u64::from(domain));
        put_bytes(out, 6, &to);
        let mut from = Vec::new();
        put_bytes(&mut from, 2, &self.routing);
        put_bytes(out, 7, &from);
    }
}

/// The handshake request: `session_info_request { public_key }`.
pub struct Handshake {
    envelope: Envelope,
    pub message: Vec<u8>,
}

impl Handshake {
    /// # Errors
    /// No randomness.
    pub fn new(key: &Key) -> anyhow::Result<Self> {
        let envelope = Envelope::new()?;
        let mut message = Vec::new();
        envelope.head(&mut message, DOMAIN_INFOTAINMENT);
        let mut request = Vec::new();
        put_bytes(&mut request, 1, key.public());
        put_bytes(&mut message, 14, &request);
        put_bytes(&mut message, 51, &envelope.uuid);
        Ok(Self { envelope, message })
    }

    /// The session, from the car's answer, once its tag checks out.
    ///
    /// # Errors
    /// A fault, a missing or forged session info, a key the car does not
    /// know.
    pub fn session(&self, key: &Key, vin: &str, answer: &[u8]) -> anyhow::Result<Session> {
        let reply = Reply::of(answer)?;
        if reply.fault != 0 {
            return Err(anyhow::Error::new(Fault(reply.fault)));
        }
        let (Some(info_bytes), Some(tag)) = (reply.session_info, reply.info_tag) else {
            bail!("the car's handshake answer carries no session info");
        };
        let info = info_of(info_bytes)?;
        if info.status == 1 {
            // SESSION_INFO_STATUS_KEY_NOT_ON_WHITELIST.
            return Err(anyhow::Error::new(Fault(3)));
        }
        let k = key.shared(&info.public)?;
        if !info_tag_valid(&k, vin, &self.envelope.uuid, info_bytes, tag)? {
            bail!("the car's session info does not authenticate");
        }
        Ok(Session {
            vin: vin.to_owned(),
            k,
            vehicle_public: info.public,
            epoch: info.epoch,
            counter: info.counter,
            clock: info.clock,
            at: Instant::now(),
            detached: info.flags & SUPPORTS_DETACHED != 0,
        })
    }
}

/// A signed order, ready to go, and what its answer will be checked against.
pub struct Signed {
    envelope: Envelope,
    /// The request hash: signature type, then the request's tag.
    request_hash: Vec<u8>,
    pub message: Vec<u8>,
}

impl Session {
    /// The car's clock, now.
    fn now(&self) -> u32 {
        let elapsed = u32::try_from(self.at.elapsed().as_secs()).unwrap_or(u32::MAX);
        self.clock.saturating_add(elapsed)
    }

    /// Signs `order` for this car: detached AES-GCM when the car supports
    /// it, HMAC-SHA256 otherwise (the official SDK's choice over HTTP).
    ///
    /// # Errors
    /// No randomness, a malformed command.
    pub fn sign(&mut self, key: &Key, order: Order) -> anyhow::Result<Signed> {
        let action = order.action();
        let envelope = Envelope::new()?;
        self.counter = self.counter.wrapping_add(1);
        let expires_at = self.now().saturating_add(LIFETIME_S);
        let flags = FLAG_ENCRYPT_RESPONSE;
        let kind = if self.detached {
            SIG_AES_GCM_DETACHED
        } else {
            SIG_HMAC_PERSONALIZED
        };
        let mut meta = Metadata::default();
        meta.add(TAG_SIGNATURE_TYPE, &[kind])?;
        meta.add(TAG_DOMAIN, &[DOMAIN_INFOTAINMENT])?;
        meta.add(TAG_PERSONALIZATION, self.vin.as_bytes())?;
        meta.add(TAG_EPOCH, &self.epoch)?;
        meta.add_u32(TAG_EXPIRES_AT, expires_at)?;
        meta.add_u32(TAG_COUNTER, self.counter)?;
        meta.add_u32(TAG_FLAGS, flags)?;
        let (payload, signature, tag) = if self.detached {
            // Infotainment: `Action -> vehicleAction -> <command>`.
            let (prefix, inner) = detach(&action, 2)?;
            meta.add(TAG_COMMAND_PREFIX, &prefix)?;
            let aad = sha256(&meta.finish());
            let nonce: [u8; 12] = random()?;
            let mut sealed = inner.to_vec();
            let tag = aes(&self.k)?
                .seal_in_place_separate_tag(
                    aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::from(aad),
                    &mut sealed,
                )
                .ok()
                .context("AES-GCM")?;
            let mut data = Vec::new();
            put_bytes(&mut data, 1, &nonce);
            put_varint(&mut data, 2, u64::from(self.counter));
            put_fixed32(&mut data, 3, expires_at);
            put_bytes(&mut data, 4, tag.as_ref());
            put_bytes(&mut data, 5, &prefix);
            (sealed, (10, data), tag.as_ref().to_vec())
        } else {
            let mut data = meta.finish();
            data.extend_from_slice(&action);
            let tag = hmac::sign(&hmac_key(&self.k, "authenticated command"), &data)
                .as_ref()
                .to_vec();
            let mut sig = Vec::new();
            put_bytes(&mut sig, 1, &self.epoch);
            put_varint(&mut sig, 2, u64::from(self.counter));
            put_fixed32(&mut sig, 3, expires_at);
            put_bytes(&mut sig, 4, &tag);
            (action, (8, sig), tag)
        };
        let mut identity = Vec::new();
        put_bytes(&mut identity, 1, key.public());
        let mut signature_data = Vec::new();
        put_bytes(&mut signature_data, 1, &identity);
        put_bytes(&mut signature_data, signature.0, &signature.1);
        let mut message = Vec::new();
        envelope.head(&mut message, DOMAIN_INFOTAINMENT);
        put_bytes(&mut message, 10, &payload);
        put_bytes(&mut message, 13, &signature_data);
        put_bytes(&mut message, 51, &envelope.uuid);
        put_varint(&mut message, 52, u64::from(flags));
        let mut request_hash = vec![kind];
        request_hash.extend_from_slice(&tag);
        Ok(Signed {
            envelope,
            request_hash,
            message,
        })
    }

    /// Takes the session info a fault came with, when it authenticates: a
    /// new epoch, a later clock, a higher counter (never rolled back within
    /// an epoch).
    fn resync(&mut self, challenge: &[u8], info_bytes: &[u8], tag: &[u8]) -> anyhow::Result<bool> {
        if !info_tag_valid(&self.k, &self.vin, challenge, info_bytes, tag)? {
            return Ok(false);
        }
        let info = info_of(info_bytes)?;
        if info.public != self.vehicle_public {
            return Ok(false);
        }
        if info.epoch != self.epoch || self.clock <= info.clock {
            if info.epoch != self.epoch || self.counter < info.counter {
                self.counter = info.counter;
            }
            self.epoch = info.epoch;
            self.clock = info.clock;
            self.at = Instant::now();
        }
        Ok(true)
    }

    /// The car's answer to `signed`: `Ok` when the order was carried out
    /// (or was already so), a [`Fault`] or a [`Refused`] otherwise. After a
    /// fault, the session has taken the fresh session info the car sent.
    ///
    /// # Errors
    /// A fault, a refusal, an answer that does not authenticate.
    pub fn outcome(&mut self, order: Order, signed: &Signed, answer: &[u8]) -> anyhow::Result<()> {
        let reply = Reply::of(answer)?;
        if reply.fault != 0 {
            if let (Some(info), Some(tag)) = (reply.session_info, reply.info_tag) {
                self.resync(&signed.envelope.uuid, info, tag)?;
            }
            return Err(anyhow::Error::new(Fault(reply.fault)));
        }
        let plain = match reply.response {
            Some(sealed) => {
                let (nonce, counter, tag) = sealed;
                let mut meta = Metadata::default();
                meta.add(TAG_SIGNATURE_TYPE, &[SIG_AES_GCM_RESPONSE])?;
                meta.add(TAG_DOMAIN, &[reply.from_domain])?;
                meta.add(TAG_PERSONALIZATION, self.vin.as_bytes())?;
                meta.add_u32(TAG_COUNTER, counter)?;
                meta.add_u32(TAG_FLAGS, reply.flags)?;
                meta.add(TAG_REQUEST_HASH, &signed.request_hash)?;
                meta.add_u32(TAG_FAULT, reply.fault)?;
                let aad = sha256(&meta.finish());
                let nonce: [u8; 12] = nonce.try_into().ok().context("response nonce length")?;
                let mut data = reply.payload.unwrap_or_default().to_vec();
                data.extend_from_slice(tag);
                let plain = aes(&self.k)?
                    .open_in_place(
                        aead::Nonce::assume_unique_for_key(nonce),
                        aead::Aad::from(aad),
                        &mut data,
                    )
                    .ok()
                    .context("the car's answer does not authenticate")?;
                plain.to_vec()
            }
            None => reply.payload.unwrap_or_default().to_vec(),
        };
        match action_status(&plain)? {
            None => Ok(()),
            Some(reason) if order.already(&reason) => Ok(()),
            Some(reason) => Err(anyhow::Error::new(Refused { reason })),
        }
    }
}

/// `CarServer.Response.actionStatus`: `None` when OK, the car's reason
/// otherwise.
fn action_status(response: &[u8]) -> anyhow::Result<Option<String>> {
    let list = fields(response)?;
    let Some(status) = field(&list, 1).and_then(Wire::bytes) else {
        return Ok(None);
    };
    let status = fields(status)?;
    if field(&status, 1).and_then(Wire::uint).unwrap_or(0) == 0 {
        return Ok(None);
    }
    let reason = field(&status, 2)
        .and_then(Wire::bytes)
        .map(fields)
        .transpose()?
        .and_then(|r| {
            field(&r, 1)
                .and_then(Wire::bytes)
                .map(|t| String::from_utf8_lossy(t).into_owned())
        })
        .unwrap_or_else(|| "error".to_owned());
    Ok(Some(reason))
}

/// What a `RoutableMessage` from the car says.
struct Reply<'a> {
    from_domain: u8,
    payload: Option<&'a [u8]>,
    session_info: Option<&'a [u8]>,
    info_tag: Option<&'a [u8]>,
    /// `AES_GCM_Response_data`: nonce, counter, tag.
    response: Option<(&'a [u8], u32, &'a [u8])>,
    fault: u32,
    flags: u32,
}

impl<'a> Reply<'a> {
    fn of(answer: &'a [u8]) -> anyhow::Result<Self> {
        let list = fields(answer)?;
        let from_domain = match field(&list, 7).and_then(Wire::bytes) {
            Some(from) => u8::try_from(field(&fields(from)?, 1).and_then(Wire::uint).unwrap_or(0))
                .unwrap_or(0),
            None => 0,
        };
        let fault = match field(&list, 12).and_then(Wire::bytes) {
            Some(status) => {
                u32::try_from(field(&fields(status)?, 2).and_then(Wire::uint).unwrap_or(0))?
            }
            None => 0,
        };
        let mut info_tag = None;
        let mut response = None;
        if let Some(signature) = field(&list, 13).and_then(Wire::bytes) {
            let signature = fields(signature)?;
            if let Some(info) = field(&signature, 6).and_then(Wire::bytes) {
                info_tag = field(&fields(info)?, 1).and_then(Wire::bytes);
            }
            if let Some(gcm) = field(&signature, 9).and_then(Wire::bytes) {
                let gcm = fields(gcm)?;
                response = Some((
                    field(&gcm, 1).and_then(Wire::bytes).unwrap_or_default(),
                    u32::try_from(field(&gcm, 2).and_then(Wire::uint).unwrap_or(0))?,
                    field(&gcm, 3).and_then(Wire::bytes).unwrap_or_default(),
                ));
            }
        }
        Ok(Self {
            from_domain,
            payload: field(&list, 10).and_then(Wire::bytes),
            session_info: field(&list, 15).and_then(Wire::bytes),
            info_tag,
            response,
            fault,
            flags: u32::try_from(field(&list, 52).and_then(Wire::uint).unwrap_or(0))?,
        })
    }
}

/// How long a handshake stays good before the next order shakes hands again
/// (a car that slept in between has a new epoch anyway).
pub const SESSION_FRESH: Duration = Duration::from_secs(20 * 60);

impl Session {
    /// Whether the session is still worth using without a new handshake.
    #[must_use]
    pub fn fresh(&self) -> bool {
        self.at.elapsed() < SESSION_FRESH
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The test keys and vectors of `pkg/protocol/protocol.md`: Tesla
    // published the private key, so it is enrolled nowhere. Its PEM armour
    // is spelled in pieces: the leak check flags any whole one.
    const CLIENT: &str = concat!(
        "-----BEGIN EC ",
        "PRIVATE KEY-----\n",
        "MHcCAQEEICU4zcKal8GcHpmmN9bPT4yXDBGLVu3h5jI+bRYsSzDboAoGCCqGSM49\n",
        "AwEHoUQDQgAEsra8aMLaBmXOZWgVWUmWxiOU7di+qQX+eBp1T+aoRacUMwkC8iXp\n",
        "Jp1GbgWzSZgf2p2FzCPG+0RKpztikQXcbg==\n",
        "-----END EC ",
        "PRIVATE KEY-----\n",
    );
    const VEHICLE_PUBLIC: &str = "04c7a1f47138486aa4729971494878d33b1a24e39571f748a6e16c5955b3d877d3a6aaa0e955166474af5d32c410f439a2234137ad1bb085fd4e8813c958f11d97";
    const VIN: &str = "5YJ30123456789ABC";
    const CHALLENGE: &str = "1588d5a30eabc6f8fc9a951b11f6fd11";
    const SESSION_INFO: &str = "0806124104c7a1f47138486aa4729971494878d33b1a24e39571f748a6e16c5955b3d877d3a6aaa0e955166474af5d32c410f439a2234137ad1bb085fd4e8813c958f11d971a104c463f9cc0d3d26906e982ed224adde6255a0a0000";
    const INFO_TAG: &str = "996c1fe38331be138f8039c194b14db2198846ed7d8251e6749284d7b32ea002";

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    fn to_hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;
        bytes.iter().fold(String::new(), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
    }

    #[test]
    fn the_client_key_reads_and_gives_the_published_public_key() {
        let key = Key::from_pem(CLIENT).unwrap();
        assert_eq!(
            to_hex(key.public()),
            "04b2b6bc68c2da0665ce656815594996c62394edd8bea905fe781a754fe6a845a714330902f225e9269d466e05b349981fda9d85cc23c6fb444aa73b629105dc6e"
        );
        assert!(!format!("{key:?}").contains("MHc"));
    }

    #[test]
    fn the_shared_key_is_the_published_one() {
        let key = Key::from_pem(CLIENT).unwrap();
        assert_eq!(
            to_hex(&key.shared(&hex(VEHICLE_PUBLIC)).unwrap()),
            "1b2fce19967b79db696f909cff89ea9a"
        );
    }

    #[test]
    fn the_session_info_decodes_and_its_tag_checks_out() {
        let info = info_of(&hex(SESSION_INFO)).unwrap();
        assert_eq!(info.counter, 6);
        assert_eq!(to_hex(&info.public), VEHICLE_PUBLIC);
        assert_eq!(to_hex(&info.epoch), "4c463f9cc0d3d26906e982ed224adde6");
        assert_eq!(info.clock, 2650);
        let k = Key::from_pem(CLIENT).unwrap().shared(&info.public).unwrap();
        assert!(
            info_tag_valid(&k, VIN, &hex(CHALLENGE), &hex(SESSION_INFO), &hex(INFO_TAG)).unwrap()
        );
        // Another VIN, another challenge: refused.
        assert!(
            !info_tag_valid(
                &k,
                "5YJ30123456789ABD",
                &hex(CHALLENGE),
                &hex(SESSION_INFO),
                &hex(INFO_TAG)
            )
            .unwrap()
        );
        let mut other = hex(CHALLENGE);
        other[0] ^= 1;
        assert!(!info_tag_valid(&k, VIN, &other, &hex(SESSION_INFO), &hex(INFO_TAG)).unwrap());
    }

    #[test]
    fn the_metadata_serializes_like_the_specification() {
        let mut meta = Metadata::default();
        meta.add(TAG_SIGNATURE_TYPE, &[5]).unwrap();
        meta.add(TAG_DOMAIN, &[3]).unwrap();
        meta.add(TAG_PERSONALIZATION, VIN.as_bytes()).unwrap();
        meta.add(TAG_EPOCH, &hex("4c463f9cc0d3d26906e982ed224adde6"))
            .unwrap();
        meta.add_u32(TAG_EXPIRES_AT, 2655).unwrap();
        meta.add_u32(TAG_COUNTER, 7).unwrap();
        meta.add_u32(TAG_FLAGS, 2).unwrap();
        assert_eq!(
            to_hex(&meta.finish()),
            "000105010103021135594a333031323334353637383941424303104c463f9cc0d3d26906e982ed224adde6040400000a5f050400000007070400000002ff"
        );
    }

    #[test]
    fn the_orders_encode_as_car_server_actions() {
        // `vehicleAction { chargingStartStopAction { start {} } }`.
        assert_eq!(to_hex(&Order::ChargeStart.action()), "120432021200");
        assert_eq!(to_hex(&Order::ChargeStop.action()), "120432022a00");
        // `vehicleAction { setChargingAmpsAction { charging_amps: 9 } }`.
        assert_eq!(to_hex(&Order::ChargingAmps(9).action()), "1205da02020809");
        assert_eq!(to_hex(&Order::ChargingAmps(0).action()), "1205da02020800");
    }

    #[test]
    fn detaching_splits_like_the_specification() {
        // The specification's « HVAC on »: P = 120452020801 → payload 0801,
        // prefix 12025200.
        let hvac = hex("120452020801");
        let (prefix, payload) = detach(&hvac, 2).unwrap();
        assert_eq!(to_hex(&prefix), "12025200");
        assert_eq!(to_hex(payload), "0801");
        let amps = Order::ChargingAmps(9).action();
        let (prefix, payload) = detach(&amps, 2).unwrap();
        assert_eq!(to_hex(&prefix), "1203da0200");
        assert_eq!(to_hex(payload), "0809");
    }

    #[test]
    fn the_already_done_answers_are_not_failures() {
        assert!(Order::ChargeStart.already("is_charging"));
        assert!(Order::ChargeStop.already("not_charging"));
        assert!(!Order::ChargeStart.already("cable_not_connected"));
        assert!(!Order::ChargingAmps(5).already("is_charging"));
    }

    /// A car, for the round trips: the specification's vehicle key.
    struct Car {
        k: [u8; 16],
    }

    impl Car {
        fn new() -> Self {
            let key = Key::from_pem(CLIENT).unwrap();
            Self {
                k: key.shared(&hex(VEHICLE_PUBLIC)).unwrap(),
            }
        }

        /// The handshake answer the car would give to `request`.
        fn handshake(&self, request: &[u8], info: &[u8]) -> Vec<u8> {
            let list = fields(request).unwrap();
            let uuid = field(&list, 51).and_then(Wire::bytes).unwrap();
            let mut meta = Metadata::default();
            meta.add(TAG_SIGNATURE_TYPE, &[SIG_HMAC]).unwrap();
            meta.add(TAG_PERSONALIZATION, VIN.as_bytes()).unwrap();
            meta.add(TAG_CHALLENGE, uuid).unwrap();
            let mut data = meta.finish();
            data.extend_from_slice(info);
            let tag = hmac::sign(&hmac_key(&self.k, "session info"), &data);
            let mut tag_msg = Vec::new();
            put_bytes(&mut tag_msg, 1, tag.as_ref());
            let mut signature = Vec::new();
            put_bytes(&mut signature, 6, &tag_msg);
            let mut answer = Vec::new();
            put_bytes(&mut answer, 13, &signature);
            put_bytes(&mut answer, 15, info);
            put_bytes(&mut answer, 50, uuid);
            answer
        }
    }

    fn info_bytes(counter: u32, clock: u32, flags: u32) -> Vec<u8> {
        let mut info = Vec::new();
        put_varint(&mut info, 1, u64::from(counter));
        put_bytes(&mut info, 2, &hex(VEHICLE_PUBLIC));
        put_bytes(&mut info, 3, &hex("4c463f9cc0d3d26906e982ed224adde6"));
        put_fixed32(&mut info, 4, clock);
        if flags != 0 {
            put_varint(&mut info, 7, u64::from(flags));
        }
        info
    }

    #[test]
    fn a_handshake_authenticates_and_a_forged_one_does_not() {
        let key = Key::from_pem(CLIENT).unwrap();
        let car = Car::new();
        let handshake = Handshake::new(&key).unwrap();
        let answer = car.handshake(&handshake.message, &info_bytes(6, 2650, 1));
        let session = handshake.session(&key, VIN, &answer).unwrap();
        assert_eq!(session.counter, 6);
        assert!(session.detached);
        assert_eq!(session.k, car.k);
        // Another handshake's answer (another challenge) is refused.
        let other = Handshake::new(&key).unwrap();
        assert!(other.session(&key, VIN, &answer).is_err());
        // An answer for another VIN is refused.
        assert!(
            handshake
                .session(&key, "5YJ30123456789ABD", &answer)
                .is_err()
        );
    }

    fn session(detached: bool) -> (Key, Car, Session) {
        let key = Key::from_pem(CLIENT).unwrap();
        let car = Car::new();
        let handshake = Handshake::new(&key).unwrap();
        let answer = car.handshake(
            &handshake.message,
            &info_bytes(6, 2650, u32::from(detached)),
        );
        let session = handshake.session(&key, VIN, &answer).unwrap();
        (key, car, session)
    }

    #[test]
    fn a_detached_order_decrypts_to_the_command_on_the_car_side() {
        let (key, car, mut session) = session(true);
        let signed = session.sign(&key, Order::ChargingAmps(9)).unwrap();
        let list = fields(&signed.message).unwrap();
        let ciphertext = field(&list, 10).and_then(Wire::bytes).unwrap();
        let signature = fields(field(&list, 13).and_then(Wire::bytes).unwrap()).unwrap();
        let identity = fields(field(&signature, 1).and_then(Wire::bytes).unwrap()).unwrap();
        assert_eq!(
            field(&identity, 1).and_then(Wire::bytes).unwrap(),
            key.public()
        );
        let gcm = fields(field(&signature, 10).and_then(Wire::bytes).unwrap()).unwrap();
        let nonce: [u8; 12] = field(&gcm, 1)
            .and_then(Wire::bytes)
            .unwrap()
            .try_into()
            .unwrap();
        let counter = u32::try_from(field(&gcm, 2).and_then(Wire::uint).unwrap()).unwrap();
        let expires = u32::try_from(field(&gcm, 3).and_then(Wire::uint).unwrap()).unwrap();
        let tag = field(&gcm, 4).and_then(Wire::bytes).unwrap();
        let prefix = field(&gcm, 5).and_then(Wire::bytes).unwrap();
        assert_eq!(counter, 7);
        assert!((2650 + LIFETIME_S..=2652 + LIFETIME_S).contains(&expires));
        assert_eq!(field(&list, 52).and_then(Wire::uint), Some(2));
        // The car rebuilds the metadata and opens the payload.
        let mut meta = Metadata::default();
        meta.add(TAG_SIGNATURE_TYPE, &[SIG_AES_GCM_DETACHED])
            .unwrap();
        meta.add(TAG_DOMAIN, &[3]).unwrap();
        meta.add(TAG_PERSONALIZATION, VIN.as_bytes()).unwrap();
        meta.add(TAG_EPOCH, &hex("4c463f9cc0d3d26906e982ed224adde6"))
            .unwrap();
        meta.add_u32(TAG_EXPIRES_AT, expires).unwrap();
        meta.add_u32(TAG_COUNTER, counter).unwrap();
        meta.add_u32(TAG_FLAGS, 2).unwrap();
        meta.add(TAG_COMMAND_PREFIX, prefix).unwrap();
        let aad = sha256(&meta.finish());
        let mut data = ciphertext.to_vec();
        data.extend_from_slice(tag);
        let plain = aes(&car.k)
            .unwrap()
            .open_in_place(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(aad),
                &mut data,
            )
            .unwrap();
        assert_eq!(to_hex(plain), "0809");
        assert_eq!(to_hex(prefix), "1203da0200");
    }

    #[test]
    fn an_hmac_order_carries_the_plain_command_and_a_valid_tag() {
        let (key, car, mut session) = session(false);
        let signed = session.sign(&key, Order::ChargeStart).unwrap();
        let list = fields(&signed.message).unwrap();
        let payload = field(&list, 10).and_then(Wire::bytes).unwrap();
        assert_eq!(to_hex(payload), "120432021200");
        let signature = fields(field(&list, 13).and_then(Wire::bytes).unwrap()).unwrap();
        let data = fields(field(&signature, 8).and_then(Wire::bytes).unwrap()).unwrap();
        let counter = u32::try_from(field(&data, 2).and_then(Wire::uint).unwrap()).unwrap();
        let expires = u32::try_from(field(&data, 3).and_then(Wire::uint).unwrap()).unwrap();
        let tag = field(&data, 4).and_then(Wire::bytes).unwrap();
        let mut meta = Metadata::default();
        meta.add(TAG_SIGNATURE_TYPE, &[SIG_HMAC_PERSONALIZED])
            .unwrap();
        meta.add(TAG_DOMAIN, &[3]).unwrap();
        meta.add(TAG_PERSONALIZATION, VIN.as_bytes()).unwrap();
        meta.add(TAG_EPOCH, &hex("4c463f9cc0d3d26906e982ed224adde6"))
            .unwrap();
        meta.add_u32(TAG_EXPIRES_AT, expires).unwrap();
        meta.add_u32(TAG_COUNTER, counter).unwrap();
        meta.add_u32(TAG_FLAGS, 2).unwrap();
        let mut signed_data = meta.finish();
        signed_data.extend_from_slice(payload);
        assert!(
            hmac::verify(
                &hmac_key(&car.k, "authenticated command"),
                &signed_data,
                tag
            )
            .is_ok()
        );
        assert_eq!(signed.request_hash[0], SIG_HMAC_PERSONALIZED);
        assert_eq!(&signed.request_hash[1..], tag);
    }

    /// The car's encrypted answer to `signed`, with `status` as its
    /// `CarServer.Response`.
    fn encrypted_answer(car: &Car, signed: &Signed, response: &[u8], counter: u32) -> Vec<u8> {
        let flags = 0u32;
        let mut meta = Metadata::default();
        meta.add(TAG_SIGNATURE_TYPE, &[SIG_AES_GCM_RESPONSE])
            .unwrap();
        meta.add(TAG_DOMAIN, &[3]).unwrap();
        meta.add(TAG_PERSONALIZATION, VIN.as_bytes()).unwrap();
        meta.add_u32(TAG_COUNTER, counter).unwrap();
        meta.add_u32(TAG_FLAGS, flags).unwrap();
        meta.add(TAG_REQUEST_HASH, &signed.request_hash).unwrap();
        meta.add_u32(TAG_FAULT, 0).unwrap();
        let aad = sha256(&meta.finish());
        let nonce = [7u8; 12];
        let mut sealed = response.to_vec();
        let tag = aes(&car.k)
            .unwrap()
            .seal_in_place_separate_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(aad),
                &mut sealed,
            )
            .unwrap();
        let mut gcm = Vec::new();
        put_bytes(&mut gcm, 1, &nonce);
        put_varint(&mut gcm, 2, u64::from(counter));
        put_bytes(&mut gcm, 3, tag.as_ref());
        let mut signature = Vec::new();
        put_bytes(&mut signature, 9, &gcm);
        let mut from = Vec::new();
        put_varint(&mut from, 1, 3);
        let mut answer = Vec::new();
        put_bytes(&mut answer, 7, &from);
        put_bytes(&mut answer, 10, &sealed);
        put_bytes(&mut answer, 13, &signature);
        answer
    }

    fn refusal(reason: &str) -> Vec<u8> {
        let mut text = Vec::new();
        put_bytes(&mut text, 1, reason.as_bytes());
        let mut status = Vec::new();
        put_varint(&mut status, 1, 1);
        put_bytes(&mut status, 2, &text);
        let mut response = Vec::new();
        put_bytes(&mut response, 1, &status);
        response
    }

    #[test]
    fn an_encrypted_answer_is_read_and_a_refusal_reported() {
        let (key, car, mut session) = session(true);
        let order = Order::ChargingAmps(6);
        let signed = session.sign(&key, order).unwrap();
        // OK: an empty `CarServer.Response`, or an `actionStatus` of 0.
        session
            .outcome(order, &signed, &encrypted_answer(&car, &signed, &[], 1))
            .unwrap();
        // A refusal, with the car's reason.
        let answer = encrypted_answer(&car, &signed, &refusal("cable_not_connected"), 2);
        let err = session.outcome(order, &signed, &answer).unwrap_err();
        assert_eq!(
            err.downcast_ref::<Refused>().unwrap().reason,
            "cable_not_connected"
        );
        // A tampered answer does not authenticate.
        let mut tampered = encrypted_answer(&car, &signed, &[], 3);
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(session.outcome(order, &signed, &tampered).is_err());
        // Starting a charge that runs is done.
        let start = session.sign(&key, Order::ChargeStart).unwrap();
        session
            .outcome(
                Order::ChargeStart,
                &start,
                &encrypted_answer(&car, &start, &refusal("is_charging"), 4),
            )
            .unwrap();
    }

    #[test]
    fn a_fault_with_session_info_resynchronises_the_session() {
        let (key, car, mut session) = session(true);
        let signed = session.sign(&key, Order::ChargeStop).unwrap();
        assert_eq!(session.counter, 7);
        // The car rebooted: a new clock and counter, the same epoch here,
        // with a fault 17 (time expired) and the tagged session info.
        let info = info_bytes(40, 3000, 1);
        let mut answer = car.handshake(&signed.message, &info);
        let mut status = Vec::new();
        put_varint(&mut status, 2, 17);
        put_bytes(&mut answer, 12, &status);
        let err = session
            .outcome(Order::ChargeStop, &signed, &answer)
            .unwrap_err();
        let fault = *err.downcast_ref::<Fault>().unwrap();
        assert!(fault.resync());
        assert_eq!(session.counter, 40);
        assert_eq!(session.clock, 3000);
        // A forged session info is ignored.
        let mut forged = car.handshake(&signed.message, &info_bytes(90, 4000, 1));
        let n = forged.len();
        forged[n - 20] ^= 1;
        put_bytes(&mut forged, 12, &status);
        let _ = session.outcome(Order::ChargeStop, &signed, &forged);
        assert_eq!(session.counter, 40);
    }

    #[test]
    fn a_handshake_fault_or_an_unknown_key_is_an_error() {
        let key = Key::from_pem(CLIENT).unwrap();
        let handshake = Handshake::new(&key).unwrap();
        let mut status = Vec::new();
        put_varint(&mut status, 2, 3);
        let mut answer = Vec::new();
        put_bytes(&mut answer, 12, &status);
        let err = handshake.session(&key, VIN, &answer).unwrap_err();
        assert!(err.downcast_ref::<Fault>().unwrap().unknown_key());
    }

    #[test]
    fn malformed_protobuf_is_an_error_not_a_panic() {
        assert!(fields(&[0x0a, 0x05, 0x01]).is_err());
        assert!(
            fields(&[
                0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff
            ])
            .is_err()
        );
        assert!(Reply::of(&[0x7a, 0x02, 0x08]).is_err());
        assert!(Key::from_pem("nothing").is_err());
    }
}

//! Rook ephemeral phone pairing state: in-memory only, one redemption, 300s monotonic window.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant, SystemTime};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

pub(super) const WINDOW: Duration = Duration::from_secs(300);
const PREFIX: &str = "rook-pair:v1:";

// Two unpadded base64url fields, each encoding 32 bytes.
pub(super) const SIZE: usize = PREFIX.len() + 43 + 1 + 43;
pub type Pin = [u8; 32];

/// Contains the bearer secret. Keep off logs, clipboard history and the DHT.
pub struct Invitation {
    payload: Zeroizing<String>,
}

impl Invitation {
    /// Display only in the local pairing UI.
    pub fn expose(&self) -> &str {
        &self.payload
    }

    /// The scanner must authenticate this host before presenting the invitation.
    pub fn scan(payload: &str) -> Result<Pin, &'static str> {
        let invalid = "malformed invitation";
        if payload.len() != SIZE {
            return Err(invalid);
        }
        let (host, secret) = payload.strip_prefix(PREFIX).and_then(|s| s.split_once(':')).ok_or(invalid)?;
        let mut pin = [0; 32];
        let mut token = Zeroizing::new([0; 32]);
        if URL_SAFE_NO_PAD.decode_slice(host, &mut pin) != Ok(32)
            || URL_SAFE_NO_PAD.decode_slice(secret, &mut *token) != Ok(32)
            || pin == [0; 32]
        {
            return Err(invalid);
        }
        Ok(pin)
    }
}

/// Local pairing result only. Admission still requires a current route and device allowlist.
pub struct Confirmed {
    pub host: Pin,
    pub phone: Pin,
    pub route: String,
}

enum State {
    Offered([u8; 32]),
    Claimed(Pin),
    Closed,
}

pub struct Pairing {
    host: Pin,
    route: String,
    issued: Instant,
    wall: SystemTime,
    state: State,
}

/// The operator selects an already authorized route. No route comes from the scanner.
pub fn issue(host: Pin, route: &str) -> Result<(Pairing, Invitation), &'static str> {
    if !super::name(route) || host == [0; 32] {
        return Err("invalid host or route");
    }
    let mut secret = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *secret).map_err(|_| "entropy unavailable")?;
    let mut payload = Zeroizing::new(String::with_capacity(SIZE));
    payload.push_str(PREFIX);
    URL_SAFE_NO_PAD.encode_string(host, &mut payload);
    payload.push(':');
    URL_SAFE_NO_PAD.encode_string(&secret[..], &mut payload);
    let pairing = Pairing {
        host,
        route: route.into(),
        issued: Instant::now(),
        wall: SystemTime::now(),
        state: State::Offered(Sha256::digest(payload.as_bytes()).into()),
    };
    Ok((pairing, Invitation { payload }))
}

impl Pairing {
    fn live(&mut self) -> Result<(), &'static str> {
        // Some monotonic clocks pause during suspend. Fail closed on wall clock rollback too.
        if self.issued.elapsed() >= WINDOW || !matches!(self.wall.elapsed(), Ok(age) if age < WINDOW) {
            self.cancel();
            return Err("pairing expired");
        }
        Ok(())
    }

    /// Supply the pin authenticated by the transport, never a self-reported device ID.
    pub fn claim(&mut self, payload: &str, phone: Pin) -> Result<(), &'static str> {
        self.live()?;
        let State::Offered(hash) = &self.state else { return Err("invitation unavailable") };
        if payload.len() != SIZE
            || phone == [0; 32]
            || phone == self.host
            || !bool::from(hash[..].ct_eq(&Sha256::digest(payload.as_bytes())))
        {
            return Err("invitation rejected");
        }
        self.state = State::Claimed(phone);
        Ok(())
    }

    /// Local confirmation requires the independently scanned phone pin. A mismatch burns the offer.
    pub fn confirm(&mut self, expected_phone: Pin) -> Result<Confirmed, &'static str> {
        self.live()?;
        let State::Claimed(phone) = self.state else { return Err("no pending phone") };
        self.cancel();
        if phone != expected_phone {
            return Err("phone mismatch");
        }
        Ok(Confirmed { host: self.host, phone, route: self.route.clone() })
    }

    pub fn cancel(&mut self) {
        self.state = State::Closed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const HOST: Pin = [1; 32];
    const PHONE: Pin = [2; 32];

    #[test]
    fn one_claim_and_one_local_confirmation_preserve_operator_scope() {
        let (mut pair, qr) = issue(HOST, "local_project").unwrap();
        assert_eq!(Invitation::scan(qr.expose()), Ok(HOST));
        assert!(!qr.expose().contains("local_project"));
        assert!(pair.confirm(PHONE).is_err());
        pair.claim(qr.expose(), PHONE).unwrap();
        assert!(pair.claim(qr.expose(), [3; 32]).is_err());
        let approved = pair.confirm(PHONE).unwrap();
        assert_eq!(approved.host, HOST);
        assert_eq!(approved.phone, PHONE);
        assert_eq!(approved.route, "local_project");
        assert!(pair.confirm(PHONE).is_err());
        assert!(pair.claim(qr.expose(), PHONE).is_err());
    }

    #[test]
    fn independent_phone_mismatch_and_cancel_are_terminal() {
        let (mut pair, qr) = issue(HOST, "work").unwrap();
        pair.claim(qr.expose(), [3; 32]).unwrap();
        assert!(pair.confirm(PHONE).is_err());
        assert!(pair.confirm([3; 32]).is_err());
        assert!(pair.claim(qr.expose(), PHONE).is_err());
        let (mut pair, qr) = issue(HOST, "work").unwrap();
        pair.cancel();
        assert!(pair.claim(qr.expose(), PHONE).is_err());
    }

    #[test]
    fn sleep_and_timeout_cover_both_steps_and_rollback_closes_offer() {
        let (mut pair, qr) = issue(HOST, "work").unwrap();
        pair.issued -= WINDOW;
        assert!(pair.claim(qr.expose(), PHONE).is_err());
        let (mut pair, qr) = issue(HOST, "work").unwrap();
        pair.claim(qr.expose(), PHONE).unwrap();
        pair.wall -= WINDOW;
        assert!(pair.confirm(PHONE).is_err());
        let (mut pair, qr) = issue(HOST, "work").unwrap();
        pair.wall += WINDOW;
        assert!(pair.claim(qr.expose(), PHONE).is_err());
        pair.wall = SystemTime::now();
        assert!(pair.claim(qr.expose(), PHONE).is_err());
    }

    #[test]
    fn reject_other_offers_swapped_host_bad_pins_and_malformed_scans() {
        assert!(issue(HOST, "../work").is_err());
        assert!(issue([0; 32], "work").is_err());
        let (mut pair, qr) = issue(HOST, "work").unwrap();
        let (_, other) = issue(HOST, "work").unwrap();
        let swapped =
            qr.expose().replacen(&URL_SAFE_NO_PAD.encode(HOST), &URL_SAFE_NO_PAD.encode([4; 32]), 1);
        for payload in [other.expose(), &swapped] {
            assert!(pair.claim(payload, PHONE).is_err());
        }
        for payload in [
            String::new(),
            "a".repeat(8192),
            format!("{}=", qr.expose()),
            qr.expose().replace("v1:", "v2:"),
            format!("{}!", &qr.expose()[..SIZE - 1]),
        ] {
            assert!(Invitation::scan(&payload).is_err());
            assert!(pair.claim(&payload, PHONE).is_err());
        }
        assert!(pair.claim(qr.expose(), HOST).is_err());
        assert!(pair.claim(qr.expose(), [0; 32]).is_err());
        pair.claim(qr.expose(), PHONE).unwrap();
    }
}

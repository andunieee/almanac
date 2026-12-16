//! Invites to a ledger, which only its leader makes: the ledger, a nonce the leader keeps until
//! it's used, and where to reach the leader. Whoever reads one asks the leader to make it a
//! member ([`crate::net::Cmd::Join`]), and joins the ledger from it.

use iroh::{EndpointAddr, PublicKey, RelayUrl};
use iroh_tickets::{ParseError, Ticket};
use rigatonn::LedgerId;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    pub ledger: LedgerId,
    pub nonce: [u8; 16],
    pub leader: PublicKey,
    pub relay: Option<RelayUrl>,
}

impl Invite {
    pub fn leader_addr(&self) -> EndpointAddr {
        let addr = EndpointAddr::new(self.leader);
        match &self.relay {
            Some(relay) => addr.with_relay_url(relay.clone()),
            None => addr,
        }
    }
}

impl Ticket for Invite {
    const KIND: &'static str = "rig";

    fn encode_bytes(&self) -> Vec<u8> {
        rmp_serde::to_vec(self).expect("an invite always encodes")
    }

    fn decode_bytes(bytes: &[u8]) -> Result<Self, ParseError> {
        rmp_serde::from_slice(bytes).map_err(|_| ParseError::verification_failed("not an invite"))
    }
}

impl fmt::Display for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode_string())
    }
}

impl FromStr for Invite {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<Invite> {
        Invite::decode_string(s.trim()).map_err(|_| anyhow::anyhow!("that isn't an invite"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_back_what_it_prints() {
        let invite = Invite {
            ledger: LedgerId([3; 32]),
            nonce: [9; 16],
            leader: iroh::SecretKey::generate().public(),
            relay: Some("https://relay.example.com".parse().unwrap()),
        };
        let text = invite.to_string();
        assert!(text.starts_with("rig"));
        assert_eq!(text.parse::<Invite>().unwrap(), invite);
        assert!("rigxyz".parse::<Invite>().is_err());
        assert!(invite.leader_addr().relay_urls().next().is_some());
    }
}

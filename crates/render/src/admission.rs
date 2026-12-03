//! Who gets a connection slot on the gateway's listeners. A client that has not yet shown a
//! valid credential holds a *pre-auth* slot: few of them, a few per peer address, and only for
//! the short head deadline. Once its credential holds it trades that slot for a session slot,
//! counted apart, so clients that never authenticate (a slow-header flood) can never take the
//! slots authenticated sessions need.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The slot counts of one listener.
#[derive(Debug, Clone, Copy)]
pub struct Slots {
    /// Clients still showing their credential, all peers together.
    pub pre_auth: usize,
    /// Clients still showing their credential, per peer address.
    pub pre_auth_per_peer: u32,
    /// Authenticated sessions.
    pub sessions: usize,
}

/// The slots of one listener.
#[derive(Debug)]
pub struct Admission {
    pre_auth: Arc<Semaphore>,
    sessions: Arc<Semaphore>,
    per_peer: Mutex<HashMap<IpAddr, u32>>,
    per_peer_max: u32,
}

/// A pre-auth slot; given back when dropped.
#[derive(Debug)]
pub struct PreAuth {
    _permit: OwnedSemaphorePermit,
    peer: IpAddr,
    owner: Arc<Admission>,
}

impl Drop for PreAuth {
    fn drop(&mut self) {
        let mut map = self
            .owner
            .per_peer
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(n) = map.get_mut(&self.peer) {
            *n -= 1;
            if *n == 0 {
                map.remove(&self.peer);
            }
        }
    }
}

impl Admission {
    pub fn new(slots: Slots) -> Arc<Admission> {
        Arc::new(Admission {
            pre_auth: Arc::new(Semaphore::new(slots.pre_auth)),
            sessions: Arc::new(Semaphore::new(slots.sessions)),
            per_peer: Mutex::new(HashMap::new()),
            per_peer_max: slots.pre_auth_per_peer,
        })
    }

    /// A pre-auth slot for a new connection from `peer`; `None` when none is free overall or
    /// for that peer.
    pub fn enter(self: &Arc<Self>, peer: IpAddr) -> Option<PreAuth> {
        let permit = Arc::clone(&self.pre_auth).try_acquire_owned().ok()?;
        let mut map = self.per_peer.lock().unwrap_or_else(|p| p.into_inner());
        // Checked before any entry is made, so a refused peer leaves none behind.
        if map.get(&peer).copied().unwrap_or(0) >= self.per_peer_max {
            return None;
        }
        *map.entry(peer).or_insert(0) += 1;
        Some(PreAuth {
            _permit: permit,
            peer,
            owner: Arc::clone(self),
        })
    }

    /// Trades a pre-auth slot for a session slot; `None` when every session slot is taken.
    pub fn authenticate(&self, pre: PreAuth) -> Option<OwnedSemaphorePermit> {
        let session = Arc::clone(&self.sessions).try_acquire_owned().ok();
        drop(pre);
        session
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_auth_slots_are_capped_overall_and_per_peer_and_sessions_apart() {
        let a = Admission::new(Slots {
            pre_auth: 3,
            pre_auth_per_peer: 2,
            sessions: 1,
        });
        let p1: IpAddr = "10.0.0.1".parse().unwrap();
        let p2: IpAddr = "10.0.0.2".parse().unwrap();
        let x1 = a.enter(p1).unwrap();
        let x2 = a.enter(p1).unwrap();
        assert!(a.enter(p1).is_none(), "per peer");
        let y1 = a.enter(p2).unwrap();
        assert!(a.enter(p2).is_none(), "overall");
        // Authenticating frees the pre-auth slot.
        let s = a.authenticate(x1).unwrap();
        let y2 = a.enter(p2).unwrap();
        assert!(a.authenticate(x2).is_none(), "one session slot");
        drop(s);
        assert!(a.authenticate(y1).is_some());
        drop(y2);
        assert!(a.enter(p1).is_some());
    }

    #[test]
    fn a_refused_peer_leaves_no_entry() {
        let a = Admission::new(Slots {
            pre_auth: 3,
            pre_auth_per_peer: 0,
            sessions: 1,
        });
        assert!(a.enter("10.0.0.9".parse().unwrap()).is_none());
        assert!(a.per_peer.lock().unwrap().is_empty());
    }
}

//! Fail-closed authorization of the exact inbound Xbox media tracks.
use crate::{
    core_party_media::{Media, Track},
    core_party_service::{invalid, Member},
    core_social,
};
use std::{
    collections::{HashMap, HashSet},
    io,
};

pub(super) const TRACKS: usize = 15;
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Probe {
    pub(super) xuid: String,
    version: u64,
    track: Track,
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Change {
    Gate(Track, bool),
    Relay(String, bool, bool), // user, allowed, muted
}
impl Change {
    pub(super) fn apply(self, media: &mut Media) -> io::Result<()> {
        match self {
            Self::Gate(track, open) => media.peer(&track, open),
            Self::Relay(xuid, allowed, muted) => media.send_policy(&xuid, allowed, muted),
        }
    }
}
#[derive(Default)]
struct Peer {
    mid: String,
    version: u64,
    checked: Option<bool>,
    in_flight: bool,
}
pub(super) struct Privacy {
    own: String,
    members: HashSet<String>,
    // Relay slots and actual GStreamer tracks have separate lifetimes.
    peers: HashMap<String, Peer>,
    tracks: HashMap<String, Track>,
    muted: HashSet<String>,
    version: u64,
    roster_pending: bool,
}
impl Privacy {
    pub(super) fn new(own: &str, members: &[Member]) -> Self {
        let mut policy = Self {
            own: own.into(),
            members: HashSet::new(),
            peers: HashMap::new(),
            tracks: HashMap::new(),
            muted: HashSet::new(),
            version: 0,
            roster_pending: false,
        };
        policy.set_members(members);
        policy
    }
    fn version(&mut self) -> u64 {
        self.version += 1;
        self.version
    }
    fn set_members(&mut self, members: &[Member]) {
        self.members = members
            .iter()
            .filter(|m| m.xuid != self.own)
            .map(|m| m.xuid.clone())
            .collect();
        self.muted.retain(|id| self.members.contains(id));
    }
    pub(super) fn suspend_roster(&mut self) -> Vec<Change> {
        self.roster_pending = true;
        self.refresh()
    }
    pub(super) fn accept_roster(&mut self, members: &[Member]) -> Vec<Change> {
        let departed: Vec<_> = self
            .members
            .iter()
            .filter(|id| !members.iter().any(|member| &member.xuid == *id))
            .cloned()
            .collect();
        let mut changes = Vec::new();
        for xuid in departed {
            changes.extend(self.remove_peer(&xuid));
        }
        self.set_members(members);
        self.roster_pending = false;
        changes.extend(self.refresh());
        changes
    }
    pub(super) fn refresh(&mut self) -> Vec<Change> {
        let version = self.version();
        let mut changes = Vec::new();
        for (xuid, peer) in &mut self.peers {
            peer.version = version;
            peer.checked = None;
            peer.in_flight = false;
            changes.extend(Self::close(xuid, self.tracks.get(&peer.mid)));
        }
        changes
    }
    fn close(xuid: &str, track: Option<&Track>) -> Vec<Change> {
        let mut out = Vec::with_capacity(2);
        if let Some(track) = track {
            out.push(Change::Gate(track.clone(), false));
        }
        out.push(Change::Relay(xuid.to_owned(), false, true));
        out
    }
    fn change(&self, xuid: &str, peer: &Peer) -> Vec<Change> {
        let allowed =
            !self.roster_pending && self.members.contains(xuid) && peer.checked == Some(true);
        let muted = !allowed || self.muted.contains(xuid);
        let Some(track) = self.tracks.get(&peer.mid) else {
            return Self::close(xuid, None);
        };
        if muted {
            vec![
                Change::Gate(track.clone(), false),
                Change::Relay(xuid.to_owned(), allowed, true),
            ]
        } else {
            vec![
                Change::Relay(xuid.to_owned(), true, false),
                Change::Gate(track.clone(), true),
            ]
        }
    }
    pub(super) fn add_peer(&mut self, xuid: String, mid: String) -> io::Result<Vec<Change>> {
        if xuid == self.own
            || !core_social::xuid(&xuid)
            || self.peers.iter().any(|(id, p)| id != &xuid && p.mid == mid)
            || (!self.peers.contains_key(&xuid) && self.peers.len() >= TRACKS)
        {
            return Err(invalid("Xbox sent a conflicting Party voice mapping"));
        }
        let mut changes = Vec::new();
        if let Some(old) = self.peers.remove(&xuid) {
            changes.extend(Self::close(&xuid, self.tracks.get(&old.mid)));
        }
        let version = self.version();
        changes.extend(Self::close(&xuid, self.tracks.get(&mid)));
        self.peers.insert(
            xuid,
            Peer {
                mid,
                version,
                ..Peer::default()
            },
        );
        Ok(changes)
    }
    pub(super) fn remove_peer(&mut self, xuid: &str) -> Vec<Change> {
        self.peers
            .remove(xuid)
            .map(|p| Self::close(xuid, self.tracks.get(&p.mid)))
            .unwrap_or_default()
    }
    pub(super) fn add_track(&mut self, track: Track) -> io::Result<Vec<Change>> {
        if self.tracks.len() >= TRACKS
            || self.tracks.contains_key(&track.mid)
            || self.tracks.values().any(|t| t.serial == track.serial)
        {
            return Err(invalid("Xbox sent a conflicting Party audio track"));
        }
        let version = self.version();
        let mut changes = Vec::new();
        for (xuid, p) in self.peers.iter_mut().filter(|(_, p)| p.mid == track.mid) {
            p.version = version;
            p.checked = None;
            p.in_flight = false;
            changes.extend(Self::close(xuid, Some(&track)));
        }
        self.tracks.insert(track.mid.clone(), track);
        Ok(changes)
    }
    pub(super) fn remove_track(&mut self, track: &Track) -> Vec<Change> {
        if self.tracks.get(&track.mid) != Some(track) {
            return Vec::new();
        }
        self.tracks.remove(&track.mid);
        let version = self.version();
        let mut changes = Vec::new();
        for (xuid, p) in self.peers.iter_mut().filter(|(_, p)| p.mid == track.mid) {
            p.version = version;
            p.checked = None;
            p.in_flight = false;
            changes.extend(Self::close(xuid, None));
        }
        changes
    }
    pub(super) fn mute(&mut self, xuid: &str, muted: bool) -> Option<Vec<Change>> {
        if !self.members.contains(xuid) {
            return None;
        }
        if muted {
            self.muted.insert(xuid.into());
        } else {
            self.muted.remove(xuid);
        }
        Some(
            self.peers
                .get(xuid)
                .map(|p| self.change(xuid, p))
                .unwrap_or_default(),
        )
    }
    pub(super) fn next_probe(&mut self) -> Option<Probe> {
        if self.roster_pending {
            return None;
        }
        let (id, peer, track) = self.peers.iter_mut().find_map(|(id, p)| {
            if p.checked.is_some() || p.in_flight || !self.members.contains(id) {
                return None;
            }
            let track = self.tracks.get(&p.mid)?.clone();
            Some((id, p, track))
        })?;
        peer.in_flight = true;
        Some(Probe {
            xuid: id.clone(),
            version: peer.version,
            track,
        })
    }
    pub(super) fn reply(&mut self, probe: Probe, allowed: bool) -> Vec<Change> {
        if self.roster_pending || !self.members.contains(&probe.xuid) {
            return Vec::new();
        }
        let Some(peer) = self.peers.get_mut(&probe.xuid) else {
            return Vec::new();
        };
        if !peer.in_flight
            || peer.version != probe.version
            || self.tracks.get(&peer.mid) != Some(&probe.track)
        {
            return Vec::new();
        }
        peer.in_flight = false;
        peer.checked = Some(allowed);
        self.change(&probe.xuid, self.peers.get(&probe.xuid).unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn member(xuid: &str) -> Member {
        Member {
            xuid: xuid.into(),
            role: None,
        }
    }
    fn track(mid: &str, serial: u32) -> Track {
        Track {
            mid: mid.into(),
            serial,
        }
    }
    fn has_open(changes: &[Change], track: &Track) -> bool {
        changes.contains(&Change::Gate(track.clone(), true))
    }

    #[test]
    fn party_privacy_requires_the_verified_roster_mapping_track_and_positive_policy() {
        let mut p = Privacy::new("1", &[member("1"), member("2")]);
        let a = track("audio0", 1);
        assert!(p.add_track(a.clone()).unwrap().is_empty());
        assert!(p
            .add_peer("3".into(), a.mid.clone())
            .unwrap()
            .contains(&Change::Gate(a.clone(), false)));
        assert!(p.next_probe().is_none());
        assert!(
            p.add_peer("2".into(), a.mid.clone()).is_err(),
            "a duplicate mid cannot remap another user"
        );
        p.remove_peer("3");
        p.add_peer("2".into(), a.mid.clone()).unwrap();
        let first = p.next_probe().unwrap();
        assert_eq!(first.xuid, "2");
        assert!(!has_open(&p.reply(first, false), &a));
        assert!(p.next_probe().is_none());
        p.refresh();
        let second = p.next_probe().unwrap();
        assert!(has_open(&p.reply(second, true), &a));
        assert!(p
            .mute("2", true)
            .unwrap()
            .contains(&Change::Gate(a.clone(), false)));
        assert!(has_open(&p.mute("2", false).unwrap(), &a));
        assert!(p.mute("1", false).is_none());
    }

    #[test]
    fn party_privacy_rejects_old_answers_after_transport_remap_and_track_reuse() {
        let mut p = Privacy::new("1", &[member("1"), member("2")]);
        let a = track("audio0", 1);
        let b = track("audio1", 2);
        p.add_track(a.clone()).unwrap();
        p.add_track(b.clone()).unwrap();
        p.add_peer("2".into(), a.mid.clone()).unwrap();
        let old = p.next_probe().unwrap();
        let remap = p.add_peer("2".into(), b.mid.clone()).unwrap();
        assert_eq!(remap[0], Change::Gate(a, false));
        assert!(p.reply(old, true).is_empty());
        let previous = p.next_probe().unwrap();
        p.remove_track(&b);
        let new = track("audio1", 3);
        p.add_track(new.clone()).unwrap();
        assert!(
            p.remove_track(&b).is_empty(),
            "late removal must not remove the replacement"
        );
        assert!(p.reply(previous, true).is_empty());
        let current = p.next_probe().unwrap();
        assert!(has_open(&p.reply(current, true), &new));
    }

    #[test]
    fn party_privacy_roster_and_policy_invalidation_close_before_any_new_grant() {
        let mut p = Privacy::new("1", &[member("1"), member("2")]);
        let a = track("audio0", 1);
        p.add_peer("2".into(), a.mid.clone()).unwrap();
        p.add_track(a.clone()).unwrap();
        let original = p.next_probe().unwrap();
        assert_eq!(p.suspend_roster()[0], Change::Gate(a.clone(), false));
        assert!(p.next_probe().is_none());
        p.accept_roster(&[member("1"), member("2")]);
        assert!(p.reply(original, true).is_empty());
        let replacement = p.next_probe().unwrap();
        p.refresh();
        let requested = p.next_probe().unwrap();
        assert!(p.reply(replacement, true).is_empty());
        p.mute("2", true).unwrap();
        assert!(!has_open(&p.reply(requested, true), &a));
        let removed = p.accept_roster(&[member("1")]);
        assert!(removed.contains(&Change::Gate(a, false)));
        assert!(p.mute("2", false).is_none() && p.next_probe().is_none());
    }
}

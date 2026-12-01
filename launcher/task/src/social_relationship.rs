//! Shared allowlist and verified relationship state. Xbox remains authoritative.
use serde_json::{json, Value};

pub(crate) const READ: &str = "xbox-social-relationship";
pub(crate) const CHANGE: &str = "xbox-social-relationship-change";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Request,
    Accept,
    Decline,
    Withdraw,
    Remove,
    Favorite,
    Unfavorite,
    Block,
    Unblock,
}
impl Action {
    pub(crate) const ALL: [Self; 9] = [
        Self::Request,
        Self::Accept,
        Self::Decline,
        Self::Withdraw,
        Self::Remove,
        Self::Favorite,
        Self::Unfavorite,
        Self::Block,
        Self::Unblock,
    ];
    pub(crate) fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.key() == key)
    }
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Request => "send-request",
            Self::Accept => "accept-request",
            Self::Decline => "decline-request",
            Self::Withdraw => "cancel-request",
            Self::Remove => "remove-friend",
            Self::Favorite => "favorite",
            Self::Unfavorite => "unfavorite",
            Self::Block => "block",
            Self::Unblock => "unblock",
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Request => "Add friend",
            Self::Accept => "Accept friend request",
            Self::Decline => "Decline friend request",
            Self::Withdraw => "Cancel friend request",
            Self::Remove => "Remove friend",
            Self::Favorite => "Add to favourites",
            Self::Unfavorite => "Remove from favourites",
            Self::Block => "Block player",
            Self::Unblock => "Unblock",
        }
    }
    pub(crate) fn confirm(self) -> bool {
        matches!(self, Self::Remove | Self::Block)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    None,
    Incoming,
    Outgoing,
    Unknown,
}
impl Request {
    fn parse(v: &str) -> Option<Self> {
        Some(match v {
            "none" => Self::None,
            "incoming" => Self::Incoming,
            "outgoing" => Self::Outgoing,
            "unknown" => Self::Unknown,
            _ => return None,
        })
    }
    fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Incoming => "incoming",
            Self::Outgoing => "outgoing",
            Self::Unknown => "unknown",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Relationship {
    pub(crate) friend: bool,
    pub(crate) favorite: bool,
    pub(crate) blocked: bool,
    pub(crate) request: Request,
    following: bool,
    follower: bool,
}
impl Relationship {
    pub(crate) fn from_value(value: &Value, peer: &str) -> Option<Self> {
        if !crate::core_social::xuid(peer) || value["xuid"].as_str() != Some(peer) {
            return None;
        }
        let friend = value["isFriend"].as_bool()?;
        let favorite = value["favorite"].as_bool()?;
        if favorite && !friend {
            return None;
        }
        Some(Self {
            friend,
            favorite,
            blocked: value["blocked"].as_bool()?,
            request: Request::parse(value["requestState"].as_str()?)?,
            following: value["isFollowing"].as_bool()?,
            follower: value["isFollower"].as_bool()?,
        })
    }
    pub(crate) fn value(&self, peer: &str) -> Value {
        json!({"xuid":peer,"isFriend":self.friend,"favorite":self.favorite,"blocked":self.blocked,"requestState":self.request.key(),"isFollowing":self.following,"isFollower":self.follower})
    }
    pub(crate) fn options(&self) -> Vec<Action> {
        use Action::{Accept, Block, Decline, Favorite, Remove, Unblock, Unfavorite, Withdraw};
        if self.blocked {
            return vec![Unblock];
        }
        let mut options = if self.friend {
            vec![if self.favorite { Unfavorite } else { Favorite }, Remove]
        } else {
            match self.request {
                Request::Incoming => vec![Accept, Decline],
                Request::Outgoing => vec![Withdraw],
                Request::None => vec![Action::Request],
                Request::Unknown => vec![],
            }
        };
        options.push(Block);
        options
    }
}

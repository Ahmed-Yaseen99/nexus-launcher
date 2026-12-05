//! Region rules from the Electron launcher, applied to real Slint controls.
//! Navigation never authorizes an action; the live registry still owns A.
use crate::input::{grid_navigation_target, navigation_beam, navigation_target, Direction, Rect};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum Region {
    Sidebar,
    Topbar,
    Social,
    Header,
    Filters,
    Hero,
    Picks,
    GamePass,
    Featured,
    Grid,
    Footer,
    Settings,
    Body,
}
impl Region {
    pub(super) fn page(self) -> bool {
        !matches!(self, Self::Sidebar | Self::Topbar | Self::Social)
    }
    fn rows(self) -> bool {
        matches!(self, Self::Grid | Self::Settings | Self::Body)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Card {
    region: Region,
    key: String,
    part: u8,
}
#[derive(Clone, Debug)]
pub(in crate::controller) struct Address {
    hint: i32,
    card: Option<Card>,
}
impl Address {
    pub(super) fn fallback(&self) -> i32 {
        if self.card.is_none() {
            self.hint
        } else {
            0
        }
    }
}

#[derive(Default)]
pub(in crate::controller) struct Layout {
    areas: HashMap<i32, Region>,
    cards: HashMap<i32, Card>,
    pub(super) active_sidebar: i32,
    pub(super) primary_sidebar: Vec<i32>,
    pub(super) preferred_body: i32,
    pub(super) more: bool,
}
impl Layout {
    pub(super) fn set(&mut self, id: i32, region: Region) {
        if id > 0 {
            self.areas.insert(id, region);
        }
    }
    pub(super) fn card(&mut self, region: Region, key: &str, id: i32, part: u8) {
        self.set(id, region);
        if id > 0 && !key.is_empty() {
            self.cards.insert(
                id,
                Card {
                    region,
                    key: key.into(),
                    part,
                },
            );
        }
    }
    pub(super) fn address(&self, id: i32) -> Address {
        Address {
            hint: id,
            card: self.cards.get(&id).cloned(),
        }
    }
    pub(super) fn resolve(&self, address: &Address) -> i32 {
        let Some(wanted) = address.card.as_ref() else {
            return address.hint;
        };
        if self.cards.get(&address.hint) == Some(wanted) {
            return address.hint;
        }
        let mut found = self.cards.iter().filter(|(_, card)| *card == wanted);
        match (found.next(), found.next()) {
            (Some((&id, _)), None) => id,
            _ => 0,
        }
    }
    pub(super) fn region(&self, id: i32) -> Region {
        self.areas.get(&id).copied().unwrap_or(Region::Body)
    }
    pub(super) fn tile_action(&self, id: i32) -> bool {
        self.cards.get(&id).is_some_and(|c| {
            c.part != 0 && matches!(c.region, Region::Grid | Region::Featured | Region::GamePass)
        })
    }

    pub(super) fn choose(
        &self,
        candidates: &[(i32, Rect)],
        focus: i32,
        direction: Direction,
        remembered: Option<&Address>,
    ) -> Option<i32> {
        use Direction::{Down, Left, Right, Up};
        use Region::*;
        let exists = |id| {
            candidates
                .iter()
                .any(|(candidate, _)| *candidate == id)
                .then_some(id)
        };
        let first = |region| {
            candidates
                .iter()
                .find(|(id, _)| self.region(*id) == region)
                .map(|(id, _)| *id)
        };
        let first_body = || {
            candidates
                .iter()
                .find(|(id, _)| self.region(*id).page())
                .map(|(id, _)| *id)
        };
        let sidebar = || exists(self.active_sidebar).or_else(|| first(Sidebar));
        let previous = || {
            remembered
                .and_then(|a| exists(self.resolve(a)))
                .filter(|id| self.region(*id).page())
        };
        let entry = || {
            previous()
                .or_else(|| exists(self.preferred_body))
                .or_else(|| first(Grid))
                .or_else(first_body)
        };
        let Some((_, from)) = candidates.iter().find(|(id, _)| *id == focus) else {
            return sidebar()
                .or_else(entry)
                .or_else(|| candidates.first().map(|p| p.0));
        };
        let region = self.region(focus);
        let matching = |allowed: &dyn Fn(Region) -> bool| {
            candidates
                .iter()
                .filter(|(id, _)| *id != focus && allowed(self.region(*id)))
                .copied()
                .collect::<Vec<_>>()
        };
        let local = || matching(&|r| r == region);
        let beam = |list: &[(i32, Rect)]| navigation_target(*from, list, direction);
        let rows = |list: &[(i32, Rect)]| grid_navigation_target(*from, list, direction);
        let nearest = |list: &[(i32, Rect)]| {
            list.iter()
                .copied()
                .min_by(|a, b| {
                    let distance = |rect: Rect| {
                        let dx = from.left + from.right - rect.left - rect.right;
                        let dy = from.top + from.bottom - rect.top - rect.bottom;
                        dx * dx + dy * dy
                    };
                    distance(a.1).total_cmp(&distance(b.1))
                })
                .map(|(id, _)| id)
        };
        let cross = |to| {
            let mut matches = matching(&|r| r == to);
            if matches!(to, Picks | GamePass)
                && matches.iter().any(|(id, _)| self.cards.contains_key(id))
            {
                matches.retain(|(id, _)| self.cards.contains_key(id));
            }
            beam(&matches).or_else(|| nearest(&matches))
        };
        if region == Sidebar {
            // Primary nav is ordered, not inferred from slightly overlapping
            // widget bounds. Unlike shortcuts in the sidebar, these are routes.
            if let Some(index) = self.primary_sidebar.iter().position(|id| *id == focus) {
                let neighbor = match direction {
                    Up => index.checked_sub(1),
                    Down => index.checked_add(1),
                    _ => None,
                };
                if let Some(id) = neighbor
                    .and_then(|i| self.primary_sidebar.get(i))
                    .and_then(|id| exists(*id))
                {
                    return Some(id);
                }
            }
            return match direction {
                Right => [1001, 1002]
                    .contains(&focus)
                    .then(|| {
                        beam(
                            &matching(&|r| r == Sidebar)
                                .into_iter()
                                .filter(|(id, _)| [1001, 1002].contains(id))
                                .collect::<Vec<_>>(),
                        )
                    })
                    .flatten()
                    .or_else(entry),
                Down => rows(&local()).or_else(|| first(Social)),
                Up => rows(&local()),
                Left => beam(&local()),
            };
        }
        if region == Topbar {
            return match direction {
                Down => entry(),
                Left => beam(&local()).or_else(sidebar),
                _ => beam(&local()),
            };
        }
        if region == Social {
            return match direction {
                Up => matching(&|r| r == Sidebar).last().map(|p| p.0),
                Left => sidebar(),
                _ => None,
            };
        }
        // Home's large tile overlaps both stacked recent cards. The strict
        // beam rejects that unequal-height geometry, so wire this crossing.
        if region == Hero && matches!(direction, Left | Right) {
            if direction == Right && matches!(focus, 1020 | 1021) {
                return matching(&|r| r == Hero)
                    .into_iter()
                    .find(|(id, _)| !matches!(id, 1020 | 1021 | 1023))
                    .map(|p| p.0);
            }
            if direction == Left && !matches!(focus, 1020 | 1021 | 1023) {
                return exists(1021);
            }
        }
        // Cards and arrows share the carousel's horizontal order. At either
        // end, stay there; Up/Down leave the shelf, not an accidental Home hit.
        if matches!(region, Picks | GamePass)
            && matches!(direction, Left | Right)
            && (self.cards.contains_key(&focus) || (1061..=1064).contains(&focus))
        {
            let edge = from.left + from.right;
            return local()
                .into_iter()
                .filter(|(id, r)| {
                    (self.cards.contains_key(id) || (1061..=1064).contains(id))
                        && if direction == Right {
                            r.left + r.right > edge + 1.
                        } else {
                            r.left + r.right < edge - 1.
                        }
                })
                .min_by(|a, b| {
                    ((a.1.left + a.1.right) - edge)
                        .abs()
                        .total_cmp(&((b.1.left + b.1.right) - edge).abs())
                })
                .map(|p| p.0);
        }
        let within = if matches!(direction, Left | Right) && matches!(region, Settings | Header) {
            navigation_beam(*from, &local(), direction, true)
        } else if region.rows() {
            rows(&local())
        } else {
            beam(&local())
        };
        if within.is_some() {
            return within;
        }
        if direction == Left {
            return sidebar();
        }
        if direction == Right {
            return None;
        }
        let explicit = match (region, direction) {
            (Grid, Up) => cross(Filters)
                .or_else(|| cross(Featured))
                .or_else(|| cross(Header)),
            (Grid, Down) => cross(Footer),
            (Filters, Up) => cross(Header),
            (Filters, Down) | (Featured, Down) | (Footer, Up) => cross(Grid),
            (Hero, Down) => cross(Picks).or_else(|| cross(GamePass)),
            (Hero, Up) => cross(Header),
            (Header, Down) => cross(Filters)
                .or_else(|| cross(Grid))
                .or_else(|| cross(Hero)),
            (Picks, Up) => cross(Hero),
            (Picks, Down) => cross(GamePass),
            (GamePass, Up) => cross(Picks).or_else(|| cross(Hero)),
            _ => None,
        };
        explicit
            .or_else(|| rows(&matching(&Region::page)))
            .or_else(|| match direction {
                Up => exists(1010).or_else(|| first(Topbar)),
                Down if !(self.more && region == Grid) => first(Social),
                _ => None,
            })
    }
}

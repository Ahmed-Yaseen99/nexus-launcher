//! Read only the geometry of mapped X11 windows owned by the active launch.
//! XRes supplies the local client's process ID. _NET_WM_PID is writable by the
//! client and is deliberately not used, even as a fallback.
use super::{xproto, GuideProcess, Monitor, Output, X};
use std::collections::HashSet;
use x11rb::protocol::{
    res::{self, ConnectionExt as _},
    xproto::ConnectionExt as _,
};

const MAX_WINDOWS: usize = 192;
const MAX_CLIENTS: usize = 4096;

fn top_levels(connection: &X, root: u32) -> Option<Vec<u32>> {
    let stacking = connection
        .intern_atom(true, b"_NET_CLIENT_LIST_STACKING")
        .ok()?
        .reply()
        .ok()?
        .atom;
    // Include direct root children for unmanaged full-screen X11 surfaces,
    // but never recurse through arbitrary subwindows or trust their PID hint.
    let children = connection.query_tree(root).ok()?.reply().ok()?.children;
    if children.len() > MAX_WINDOWS {
        return None;
    }
    let mut windows = Vec::new();
    if stacking != 0 {
        let property = connection
            .get_property(
                false,
                root,
                stacking,
                xproto::AtomEnum::WINDOW,
                0,
                MAX_WINDOWS as u32 + 1,
            )
            .ok()?
            .reply()
            .ok()?;
        if property.type_ == u32::from(xproto::AtomEnum::WINDOW) {
            if property.bytes_after != 0 || property.value_len as usize > MAX_WINDOWS {
                return None;
            }
            windows.extend(property.value32()?);
        } else if property.type_ != 0 {
            return None;
        }
    }
    let mut known: HashSet<_> = windows.iter().copied().collect();
    windows.extend(children.into_iter().filter(|id| known.insert(*id)));
    (windows.len() <= MAX_WINDOWS).then_some(windows)
}

fn owned_windows(connection: &X, root: u32, process: GuideProcess) -> Option<Vec<u32>> {
    let windows = top_levels(connection, root)?;
    if windows.is_empty() {
        return None;
    }
    let version = connection.res_query_version(1, 2).ok()?.reply().ok()?;
    if (version.server_major, version.server_minor) < (1, 2) {
        return None;
    }
    let clients = connection.res_query_clients().ok()?.reply().ok()?.clients;
    if clients.len() > MAX_CLIENTS {
        return None;
    }
    let base = |id: u32| {
        clients
            .iter()
            .find(|client| {
                client.resource_base != 0 && id & !client.resource_mask == client.resource_base
            })
            .map(|client| client.resource_base)
    };
    let mut candidates: Vec<_> = windows
        .into_iter()
        .filter(|id| *id != root)
        .filter_map(|id| Some((id, base(id)?)))
        .collect();
    let mut unique = HashSet::new();
    let specs: Vec<_> = candidates
        .iter()
        .filter(|(_, base)| unique.insert(*base))
        .map(|(_, base)| res::ClientIdSpec {
            client: *base,
            mask: res::ClientIdMask::LOCAL_CLIENT_PID,
        })
        .collect();
    if specs.is_empty() {
        return None;
    }
    let reply = connection.res_query_client_ids(&specs).ok()?.reply().ok()?;
    if reply.ids.len() > specs.len() {
        return None;
    }
    let owners: HashSet<_> = reply
        .ids
        .into_iter()
        .filter_map(|row| {
            if row.spec.mask != res::ClientIdMask::LOCAL_CLIENT_PID
                || !unique.contains(&row.spec.client)
            {
                return None;
            }
            let [pid] = *row.value.as_slice() else {
                return None;
            };
            process.contains(pid).then_some(row.spec.client)
        })
        .collect();
    candidates.retain(|(_, base)| owners.contains(base));
    Some(candidates.into_iter().map(|(id, _)| id).collect())
}

fn visible_bounds(connection: &X, root: u32, window: u32) -> Option<Monitor> {
    let attributes = connection
        .get_window_attributes(window)
        .ok()?
        .reply()
        .ok()?;
    if attributes.map_state != xproto::MapState::VIEWABLE
        || attributes.class != xproto::WindowClass::INPUT_OUTPUT
    {
        return None;
    }
    let geometry = connection.get_geometry(window).ok()?.reply().ok()?;
    if geometry.root != root || geometry.width == 0 || geometry.height == 0 {
        return None;
    }
    let bounds = connection
        .translate_coordinates(window, root, 0, 0)
        .ok()?
        .reply()
        .ok()?;
    bounds.same_screen.then(|| Monitor {
        x: bounds.dst_x.into(),
        y: bounds.dst_y.into(),
        w: geometry.width.into(),
        h: geometry.height.into(),
    })
}
fn area(a: Monitor, b: Monitor) -> u64 {
    let w = (a.x + a.w as i32).min(b.x + b.w as i32) - a.x.max(b.x);
    let h = (a.y + a.h as i32).min(b.y + b.h as i32) - a.y.max(b.y);
    w.max(0) as u64 * h.max(0) as u64
}
fn select(outputs: &[Output], windows: impl Iterator<Item = Monitor>) -> Option<&Output> {
    let mut best = None;
    for window in windows {
        let mut candidate = None;
        let mut overlap = 0;
        for output in outputs {
            let current = area(window, output.bounds);
            if current > overlap {
                overlap = current;
                candidate = Some(output);
            } else if current == overlap {
                candidate = None;
            }
        }
        // A window splitting itself equally between outputs supplies no hint.
        if let Some(output) = candidate {
            let score = (overlap, u64::from(window.w) * u64::from(window.h));
            if best.is_none_or(|(old, _)| score >= old) {
                best = Some((score, output));
            }
        }
    }
    best.map(|(_, output)| output)
}

pub(super) fn locate<'a>(
    connection: &X,
    root: u32,
    outputs: &'a [Output],
    process: GuideProcess,
) -> Option<&'a Output> {
    if outputs.len() < 2 || !process.live() {
        return None;
    }
    let windows = owned_windows(connection, root, process)?;
    let selected = select(
        outputs,
        windows
            .into_iter()
            .filter_map(|window| visible_bounds(connection, root, window)),
    );
    // No choice survives the captured leader dying or its PID being reused
    // while the server was supplying geometry. This never becomes auth state.
    selected.filter(|_| process.live())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guide_game_output_overlap_is_not_pointer_location_or_equal_split() {
        let rect = |x, w| Monitor { x, y: 0, w, h: 800 };
        let outputs = [
            Output {
                atom: 1,
                primary: false,
                bounds: rect(-1280, 1280),
            },
            Output {
                atom: 2,
                primary: true,
                bounds: rect(0, 1280),
            },
        ];
        assert_eq!(
            select(&outputs, [rect(-800, 1000)].into_iter())
                .unwrap()
                .atom,
            1
        );
        assert_eq!(
            select(&outputs, [rect(-800, 700), rect(40, 1000)].into_iter())
                .unwrap()
                .atom,
            2
        );
        assert!(select(&outputs, [rect(-400, 800)].into_iter()).is_none());
        assert!(select(&outputs, [rect(2000, 300)].into_iter()).is_none());
    }
}

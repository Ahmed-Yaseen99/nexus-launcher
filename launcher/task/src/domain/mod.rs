//! Domain layer: the real `AppSnapshot` and API result shapes, plus pure ports
//! of the source helpers the views need. No UI types live here.

pub mod connection;
pub mod json;
pub mod snapshot;
pub mod util;
pub mod wire;

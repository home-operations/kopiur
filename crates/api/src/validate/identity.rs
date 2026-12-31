//! Kopia identity validators: component/path shape, cross-policy collision
//! detection, and the fork guards behind `allow-identity-change`.

mod collision;
mod fork;
mod recording;
mod shape;

pub use collision::*;
pub use fork::*;
pub use recording::*;
pub use shape::*;

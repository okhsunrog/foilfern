//! Physical board viewing, corresponding to upstream's SceneBuilder3D/OpenGlView.
//! Core supplies canonical geometry; earcutr triangulates material regions and
//! Bevy handles GPU rendering. No CAD or GPU state enters core.
mod camera;
mod error;
pub mod look;
mod marking;
mod mesh;
mod pose;
pub mod renderer;
mod solder;

pub use camera::OrbitCamera;
pub use error::{Error, Result};
pub use marking::Marking;
pub use mesh::{BoardMesh, BoardSnapshot, Finish, MeshPart, SurfaceRole};
pub use pose::Pose;

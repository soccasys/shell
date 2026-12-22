//! Multi-signal local Markov next-command prediction engine (`FR-7`, `FR-8`).

pub mod normalize;
pub mod scorer;

pub use normalize::normalize_command;
pub use scorer::{PredictionCandidate, predict_next_commands};

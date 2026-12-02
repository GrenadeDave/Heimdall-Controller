//! Local persistence for first-party controller decisions.

pub mod activation;
pub mod arcade;
pub mod arcade_blackjack;
pub mod arcade_boards;
pub mod arcade_casino;
pub mod arcade_chess;
pub mod arcade_dice;
pub mod arcade_games;
pub mod arcade_holdem;
pub mod arcade_http;
pub mod arcade_puzzles;
pub mod arcade_replay;
pub mod arcade_rng;
pub mod arcade_tables;
pub mod atlas;
mod authority_store;
pub mod auto_grant;
pub mod backup;
pub mod backup_index;
pub mod backup_jobs;
pub mod backup_schedule;
pub mod bridge;
pub mod bridge_wire;
pub mod chat;
pub mod cleanup;
pub mod cleanup_archive;
pub mod cleanup_jobs;
pub mod cleanup_observation;
pub mod commands;
pub mod distance_settings;
pub mod lobby;
pub mod panel_settings;
pub mod player;
pub mod presence;
pub mod refresh;
pub mod registry;
pub mod terrain;
pub mod token_file;

pub use authority_store::{
    AuthorityStore, Command, Decision, HOLD_REASONS, HoldAction, HoldSide, HoldView,
    NodeEnrollment, PlayerRegistration, Revocation, StoreError,
};

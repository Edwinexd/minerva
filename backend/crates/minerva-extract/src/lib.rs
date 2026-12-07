//! Text extraction from PDFs (`pdf`) and web pages (`html`).
//!
//! Kept free of the database, the network and the model engine: the
//! isolated `minerva-webfetch` service links it to parse what it fetches,
//! and `minerva-pipeline` re-exports it for ingest and uploads.

pub mod html;
pub mod pdf;

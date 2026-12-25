//! The single integration-test binary: every suite lives here as a module
//! so a full `cargo test` links (and macOS Gatekeeper-scans) one
//! executable instead of ~65.
//!
//! Every test gets its own database (`common::db`), so the suites run in
//! parallel. The ones that change process env vars live in the separate
//! `integration_env` binary instead.

mod common;

mod abyssal_statistics;
mod account_characters;
mod admin_activity;
mod admin_scheduler;
mod admin_scopes;
mod alliances;
mod appraise;
mod assets;
mod blocked_users;
mod calculator;
mod character_contracts;
mod characters;
mod client_resources;
mod collection_auto_sync;
mod collection_locations;
mod collections;
mod contract_expiry;
mod contract_relists;
mod contracts;
mod cross_site;
mod display;
mod docs;
mod donations;
mod estimator;
mod estimator_forest;
mod estimator_training;
mod eve_mails;
mod fitting;
mod historic_sales;
mod i18n;
mod linked_accounts;
mod locations;
mod market_histories;
mod moderator_contracts;
mod module_api;
mod module_import;
mod module_ingestion;
mod module_parsing;
mod module_pricing;
mod module_stats_cache;
mod nav;
mod notes;
mod offers;
mod og_service;
mod patreon;
mod personal_contracts;
mod personal_modules;
mod premium_gift;
mod premium_page;
mod premium_plan;
mod promotions;
mod public_api;
mod public_assets;
mod raffles;
mod reference_db;
mod rescore;
mod route_guards;
mod routes;
mod schema;
mod sde_meta;
mod sde_pipeline;
mod search;
mod search_alerts;
mod sell;
mod settings;
mod sidebar;
mod sitemap;
mod sso;
mod statistics;
mod structures;
mod tokens;
mod ui_contract;
mod workbench;
mod ws;

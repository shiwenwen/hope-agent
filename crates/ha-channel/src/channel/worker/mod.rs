pub(crate) mod approval;
pub(crate) mod ask_user;
mod delivery_report;
mod dispatcher;
pub(crate) mod eviction_watcher;
mod media;
mod menu;
mod model_picker;
pub(crate) mod pipeline;
pub(crate) mod provider_lane;
mod receipts;
mod slash;
pub(crate) mod slash_callback;
mod startup_state;
pub(crate) mod startup_watcher;
mod streaming;
pub(crate) mod tasks;
mod turn_queue;

pub(crate) use delivery_report::report_delivery_failure;
pub use dispatcher::spawn_dispatcher;
pub(crate) use dispatcher::{deliver_media_to_chat_with_guard, send_text_chunks_with_guard};
pub use eviction_watcher::spawn_channel_eviction_watcher;
pub use startup_watcher::spawn_startup_notifier;

#[cfg(test)]
mod tests;

//! Data inside an iOS simulator or Apple device: notifications, the cover sheet, Core Data, device moves and `devicectl`.
//! Pure, above `sim-core`: no FFI.

pub mod apple_device_type;
pub mod car_templates;
pub mod clone_relocate;
pub mod clone_slots;
pub mod core_data;
pub mod devicectl;
pub mod dtx;
pub mod ios_cover_sheet;
pub mod ios_error_text;
pub mod ios_notification_settings;
pub mod ios_notifications;
pub mod notification_feed;
pub mod notification_tray;
pub mod sim_move;
pub mod simctl_failure;
pub mod tcc_photos;
pub mod uikit_updates;

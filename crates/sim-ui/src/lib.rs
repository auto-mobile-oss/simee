//! What is on a device's screen and acting on it: selectors, tree diffs, settle and retry, screen graphs and the agent gym.
//! Pure, above `sim-core`: no FFI.

pub mod act_retry;
pub mod act_settle;
pub mod alert_policy;
pub mod car_rotary;
pub mod coordinate_space;
pub mod crop;
pub mod devtools;
pub mod devtools_actions;
pub mod devtools_elements;
pub mod devtools_store;
pub mod diff;
pub mod explore;
pub mod focus_identity;
pub mod focus_nav;
pub mod focus_walk;
pub mod gesture_classify;
pub mod getevent;
pub mod getevent_pen;
pub mod gym;
pub mod input_nodes;
pub mod ios_screen;
pub mod nav_graph;
pub mod node_text;
pub mod pin_dialog;
pub mod screen_graph;
pub mod sdk_channel;
pub mod selector;
pub mod share_sheet;
pub mod soft_keyboard;
pub mod system_alert;
pub mod visual_baseline;

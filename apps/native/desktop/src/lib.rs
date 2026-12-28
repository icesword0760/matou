// The desktop probes also include the Workspace source and use the same parser.
extern crate self as matou_native_desktop;

pub mod assets;
pub mod card_context_menu;
pub mod carousel_motion;
pub(crate) mod clipboard_materials;
mod conversation_cards;
mod conversation_input;
pub mod conversation_preferences;
mod conversation_skin;
mod conversation_style;
pub mod card_status_strip;
mod conversation_states;
pub mod conversation_view;
pub mod conversation_wiring;
pub mod dag_canvas;
pub mod detach_window;
pub mod dispatch_roles_panel;
pub mod dispatch_settings;
pub mod instance_open;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod markdown_links;
pub mod notification_sound;
pub mod provider_brand;
pub mod provider_context_editor;
mod provider_settings;
pub mod quick_skin_popover;
pub mod runtime_bridge;
mod settings_shell;
pub mod skin_decorations;
pub mod skin_engine;
pub mod skin_poster;
pub use settings_shell::claude_role_assignments;
pub mod system_notifications;
pub mod team_member_card;
pub mod terminal_input;
mod terminal_scrollbar;
pub mod terminal_surface;
pub mod theme_tokens;
pub mod window_registry;
pub mod right_drawer;
pub mod workspace;
pub use workspace::database_recovery_page;

pub mod tab_dialog_style;

pub mod rename_input;
pub mod sidebar_scrollbar;

pub mod workspace_drag;

pub mod ui_text;

pub mod history_view;

pub mod recovery_water;

#[cfg(target_os = "macos")]
pub mod recovery_water_macos;
pub mod recovery_water_skia;

pub mod egress_panel;
pub mod recovery_water_view;
pub mod shortcut_panel;
pub mod split_tree;
pub mod startup_logo_loader;
pub mod update_popover;
pub mod workspace_board;

#[cfg(any(target_os = "windows", test))]
pub mod windows_theme;
pub mod windows_titlebar;
mod conversation_materials;

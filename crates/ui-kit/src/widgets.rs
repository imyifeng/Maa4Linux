//! Thin wrappers around gpui-component primitives.
//!
//! Pages import widgets from here rather than from `gpui-component`, so a
//! future replacement (or ADR-0004 fallback) only touches this module. The
//! wrappers stay deliberately small: at this stage they are re-exports plus
//! the theme bridge in [`crate::theme`].

pub use gpui_component::{
    Disableable, IndexPath, Root, WindowExt,
    button::Button,
    checkbox::Checkbox,
    dialog::{AlertDialog, Dialog},
    input::{Input, InputEvent, InputState},
    notification::Notification,
    select::{SearchableVec, Select, SelectEvent, SelectState},
    switch::Switch,
};

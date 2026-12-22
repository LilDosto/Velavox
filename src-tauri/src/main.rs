//! Velavox desktop entry point
//! Delegates entirely to the library crate.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    ld_chat_lib::run();
}

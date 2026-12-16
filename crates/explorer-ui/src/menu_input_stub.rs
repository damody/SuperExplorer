//! Non-Windows menu input boundary. Win32 swaps to an English keyboard layout and closes the
//! IME while a menu is open; Linux input methods are left untouched.

pub(crate) struct MenuInputGuard;

pub(crate) const fn prepare(_owner: u64) -> MenuInputGuard {
    MenuInputGuard
}

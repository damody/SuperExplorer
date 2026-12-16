//! Linux counterpart of the elevated-launch guard. There is no UAC split token to drop, so the
//! UI simply runs as the invoking user.

#[allow(
    clippy::unnecessary_wraps,
    reason = "keeps the Windows `relaunch_if_elevated` signature for the shared entry point"
)]
pub(super) fn relaunch_if_elevated() -> anyhow::Result<bool> {
    Ok(false)
}

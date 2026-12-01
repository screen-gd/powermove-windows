//! Windows stand-in for `mcp_extensions` (main-thread realms for windowless
//! MCP pages): the AppKit run loop and hosts do not exist here yet.
use pm_compat_runner::host::ExtensionHost;
use pm_render::text::host::RenderFonts;
use std::sync::Arc;

/// Watch an extension host's window for MCP; pending.
pub(crate) fn watch(_host: &Arc<ExtensionHost>) {
    pm_shell::pending("mcp extension watch");
}

/// Run `work` on a worker with the font services realms need; pending.
pub(crate) fn run(
    _work: impl FnOnce(RenderFonts) -> anyhow::Result<()> + Send + 'static,
) -> anyhow::Result<()> {
    pm_shell::pending("mcp extension realm");
    Err(anyhow::anyhow!(
        "MCP extension realms need a hosted window on Windows"
    ))
}

//! Windows: the effect-lab sweep renders text labels through AppKit on
//! macOS; the whole tool reports pending until a DirectWrite label pass.
use pm_mcp::effect_lab::{Context, Request};
use pm_mcp::services::ToolOutput;
use pm_protocol::definitions::DefinitionSnapshot;
use serde_json::Value;

pub(crate) fn render(
    _request: &Request,
    _context: &Context,
    _definition: &DefinitionSnapshot,
    _composition_png: Option<&[u8]>,
    _stop: &dyn Fn() -> bool,
) -> anyhow::Result<ToolOutput> {
    pm_shell::pending("effect lab");
    anyhow::bail!("the effect lab is macOS-only for now")
}

pub(crate) fn probe(_definition: &DefinitionSnapshot) -> anyhow::Result<Value> {
    pm_shell::pending("effect lab probe");
    anyhow::bail!("the effect lab is macOS-only for now")
}

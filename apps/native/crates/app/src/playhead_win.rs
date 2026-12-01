//! Windows stand-in for `crate::playhead`: the timeline's playhead and
//! skimmer are Core Animation layers driven by the display link on macOS.
//! There are no overlay layers under the GPUI surface on Windows yet, so the
//! structures keep the call shape and draw nothing.

/// The playhead's accent hairline with its motion trail — pending.
pub struct Playhead;

impl Playhead {
    pub fn new<P, L>(_parent: &P, _line: L) -> Self {
        pm_shell::pending("Playhead");
        Self
    }
    pub fn style(&self, _t: &pm_design::Tokens, _scale: f64) {}
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        &mut self,
        _x: f64,
        _travel: f64,
        _tracks_left: f64,
        _bottom: f64,
        _line: f64,
        _tall: f64,
        _ruler: f64,
        _moving: bool,
        _t: &pm_design::Tokens,
    ) {
    }
    pub fn marks(
        &mut self,
        _marks: &[pm_panel_timeline::graph_render::Mark],
        _height: f64,
        _scale: f64,
        _t: &pm_design::Tokens,
    ) {
    }
    pub fn hide(&mut self) {}
}

/// The skimmer's readout over the ruler — pending.
pub struct Skimmer;

impl Skimmer {
    pub fn new<P>(_parent: &P, _t: &pm_design::Tokens) -> Self {
        pm_shell::pending("Skimmer");
        Self
    }
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        &mut self,
        _x: f64,
        _top: f64,
        _bottom: f64,
        _code: &str,
        _height: f64,
        _scale: f64,
        _t: &pm_design::Tokens,
    ) {
    }
    pub fn hide(&mut self) {}
}

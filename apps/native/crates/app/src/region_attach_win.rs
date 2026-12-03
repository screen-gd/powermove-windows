//! The Windows picker returns a rectangle. Read its pixels from the viewer or GPUI.
use super::*;

fn viewer_readback_width([w, h]: [f64; 2]) -> u32 {
    (w * (f64::from(MAX_CAPTURE_EDGE) / w.max(h)).min(1.))
        .floor()
        .clamp(1., 1280.) as u32
}
/// `rgba`'s pixels (`width` wide) inside `x, y, w, h`, clamped to the image.
pub(crate) fn crop(
    rgba: &[u8],
    width: u32,
    height: u32,
    (x, y, w, h): (u32, u32, u32, u32),
) -> (u32, u32, Vec<u8>) {
    let stride = width as usize * 4;
    if stride.checked_mul(height as usize).is_none_or(|len| len > rgba.len()) {
        return (0, 0, Vec::new());
    }
    let (x, y) = (x.min(width), y.min(height));
    let (w, h) = (w.min(width - x), h.min(height - y));
    let row_bytes = w as usize * 4;
    let mut out = Vec::with_capacity(row_bytes * h as usize);
    for row in y..y + h {
        let start = row as usize * stride + x as usize * 4;
        out.extend_from_slice(&rgba[start..start + row_bytes]);
    }
    (w, h, out)
}

/// Capture from the editor after GPUI returns the Controller to the app.
/// Both layout metadata and a window redraw call back into the Controller.
fn with_region_panels(
    shell: Option<WeakEntity<pm_shell::view::Editor>>,
    rect: (f64, f64, f64, f64),
    window: &mut Window,
    cx: &mut App,
    capture_window: bool,
    capture: impl FnOnce(Vec<serde_json::Value>, &mut Window, &mut App) + 'static,
) {
    window.defer(cx, move |window, cx| {
        if capture_window {
            // Draw into the buffer for readback without presenting a frame.
            window.draw(cx).clear(cx);
        }
        let shell = shell.as_ref().and_then(WeakEntity::upgrade);
        let bounds = if capture_window && rect.2 == 0. && rect.3 == 0. {
            let Size { width, height } = window.viewport_size();
            (0., 0., f32::from(width) as f64, f32::from(height) as f64)
        } else {
            rect
        };
        let panels = region_panels(shell.as_ref().map(|shell| shell.read(cx)), bounds, cx);
        capture(panels, window, cx);
    });
}

/// Read the viewer's settled picture on the capture worker. Fetching its status
/// can wait for the engine mutex, even when a completed frame is available.
fn shown_picture(
    viewer: &pm_engine_service::Viewer,
    doc: u64,
    revision: u64,
    time: f64,
) -> Option<pm_engine_service::Picture> {
    let status = viewer.status();
    let (frame, picture) = (status.frame?, status.settled_picture?);
    let at = picture.time.get() as f64 / pm_protocol::common::TICKS_PER_SECOND as f64;
    (picture.stamp.doc_id == doc
        && picture.stamp.revision == revision
        && picture.stamp.revision == frame.stamp.revision
        && picture.time == frame.time
        && (at - time).abs() < 1e-3)
        .then_some(picture)
}

impl Controller {
    /// The box the person selected, captured and attached to the visible
    /// thread (errors are told in the Agent's own place).
    pub(crate) fn attach_region(
        &mut self,
        rect: (f64, f64, f64, f64),
        agent_project: String,
        agent_thread: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let region = self.composition_frame().and_then(|f| {
            composition_region(
                rect,
                (f32::from(f.origin.x) as f64, f32::from(f.origin.y) as f64),
                f.scale,
                f.size,
            )
        });
        let captured_time = self.time();
        let mut target_context = self.region_target_context(rect, region.is_none() && rect.2 == 0. && rect.3 == 0., region, captured_time);
        let captured_publication = self.published.clone();
        let capture_kernel = self.kernel.clone();
        let caption = if region.is_some() {
            format!("Viewer · {}", clock(captured_time))
        } else {
            "Powermove".into()
        };
        let runtime = self.builtins.runtime.clone();
        let dimensions = self.dimensions;
        let project = self.session.as_ref().map(|s| s.project.clone());
        let viewer =
            if region.is_some() && self.settling.is_none() && !self.awaiting_extension_effects() {
                self.viewer.clone().zip(
                    self.published
                        .as_ref()
                        .map(|p| (p.snapshot.doc_id, p.revision())),
                )
            } else {
                None
            };
        let this = cx.weak_entity();
        with_region_panels(
            self.shell.clone(),
            rect,
            window,
            cx,
            region.is_none(),
            move |panels, window, cx| {
                target_context["panels"] = serde_json::json!(panels);
                let job: Box<dyn FnOnce() -> Result<CapturePixels, String> + Send> = match region {
                    Some(region) => {
                        let Some(project) = project else { return };
                        let (time, size) = (captured_time, dimensions);
                        Box::new(move || {
                            // At most 1280 wide; the region scales with it. The
                            // picture the viewer shows at the playhead when it has
                            // settled (read back, no render: the chip is there at
                            // once), else the agent's own still, rendered.
                            let width = viewer_readback_width(size);
                            let shown = viewer.and_then(|(viewer, (doc, revision))| {
                                shown_picture(&viewer, doc, revision, time)
                            });
                            let (w, h, rgba) = match shown.and_then(|p| p.srgb8(width)) {
                                Some(read) => read,
                                None => decode_png(&crate::mcp::still(&project, time, width)?)?,
                            };
                            let at_x = |v: u32| (v as f64 * f64::from(w) / size[0]).round() as u32;
                            let at_y = |v: u32| (v as f64 * f64::from(h) / size[1]).round() as u32;
                            let whole =
                                region == (0, 0, size[0].round() as u32, size[1].round() as u32);
                            let (cw, ch, cut) = crop(
                                &rgba,
                                w,
                                h,
                                (
                                    at_x(region.0).min(w.saturating_sub(1)),
                                    at_y(region.1).min(h.saturating_sub(1)),
                                    at_x(region.2).max(1),
                                    at_y(region.3).max(1),
                                ),
                            );
                            let name = if whole {
                                format!("Frame {}.png", clock(time))
                            } else {
                                format!("Frame {} selection.png", clock(time))
                            };
                            Ok((name, cw, ch, cut))
                        })
                    }
                    None => {
                        let frame = window.render_to_image();
                        window.refresh();
                        let Ok(frame) = frame else { return };
                        let scale = window.scale_factor() as f64;
                        let (fw, fh) = (frame.width(), frame.height());
                        let (x, y, w, h) = rect;
                        let region = if w == 0. && h == 0. {
                            (0, 0, fw, fh)
                        } else {
                            let s = |v: f64| (v * scale).round().max(0.) as u32;
                            (s(x), s(y), s(w).max(1), s(h).max(1))
                        };
                        target_context["area"] = serde_json::json!([
                            region.0.min(fw) as f64 / scale,
                            region.1.min(fh) as f64 / scale,
                            region.2.min(fw.saturating_sub(region.0)) as f64 / scale,
                            region.3.min(fh.saturating_sub(region.1)) as f64 / scale,
                        ]);
                        let rgba = frame.into_raw();
                        Box::new(move || {
                            let (cw, ch, cut) = crop(&rgba, fw, fh, region);
                            Ok(("Powermove selection.png".into(), cw, ch, cut))
                        })
                    }
                };
                cx.spawn(async move |cx| {
                    let outcome = run_capture(cx.background_executor(), move || {
                        let current_capture = || {
                            captured_publication.as_ref().is_none_or(|p| {
                                capture_kernel.published(&p.project).is_some_and(|now| {
                                    now.snapshot.doc_id == p.snapshot.doc_id
                                        && now.revision() == p.revision()
                                        && now.snapshot.open_comp() == p.snapshot.open_comp()
                                })
                            })
                        };
                        if !current_capture() {
                            return Err(
                            "The document changed before region capture. Select the region again."
                                .into(),
                        );
                        }
                        if let Some(p) = &captured_publication {
                            let (layers, unavailable) = region_layers(p, region, captured_time);
                            target_context["selection"] = json!(p.selection.layers());
                            target_context["layersUnderBox"] = serde_json::json!(layers);
                            target_context["unavailableLayerBounds"] =
                                serde_json::json!(unavailable);
                        }
                        let record = region_record(job()?, target_context, &caption)?;
                        if !current_capture() {
                            return Err(
                            "The document changed during region capture. Select the region again."
                                .into(),
                        );
                        }
                        runtime.ok_or("The Agent panel closed.")?.agent_attach_for(
                            &agent_project,
                            &agent_thread,
                            vec![record],
                        )
                    })
                    .await;
                    if let Err(message) = outcome {
                        let _ = this.update(cx, |v, cx| {
                            v.errors.borrow_mut().tell("Agent", &message);
                            cx.notify();
                        });
                    }
                })
                .detach();
            },
        );
    }
}

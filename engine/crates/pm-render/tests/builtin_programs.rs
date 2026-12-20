//! Every built-in effect and transition (`effects/builtins.json`) builds
//! its GPU program natively and draws: the app attaches no WebGL fallback
//! runner, so a built-in that needs one cannot draw at all (the effect lab
//! once failed on `blur` this way on Direct3D 12).

use pm_protocol::color::Precision;
use pm_protocol::definitions::DefinitionKind;
use pm_render::effects::Status;
use pm_render::effects::plan::{effect_step, transition_step};
use pm_render::{Renderer, builtin_definitions};

/// A 64x36 working target filled with a ramp, so every effect has
/// something to change.
fn input(r: &Renderer, seed: f32) -> pm_gpu::Target {
    let (w, h) = (64, 36);
    let target = pm_gpu::Target::new(
        r.device(),
        "input",
        w,
        h,
        wgpu::TextureFormat::Rgba16Float,
        pm_gpu::target::working_usage(),
    );
    let mut halves = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            for v in [x as f32 / w as f32, y as f32 / h as f32, seed, 1.0] {
                halves.extend_from_slice(&pm_gpu::readback::f32_to_half(v).to_le_bytes());
            }
        }
    }
    r.queue().write_texture(
        target.texture.as_image_copy(),
        &halves,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(w * 8),
            rows_per_image: Some(h),
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    target
}

#[test]
fn every_builtin_builds_natively_and_draws() {
    let mut r = Renderer::headless().unwrap();
    let set = builtin_definitions();
    assert_eq!(set.definitions.len(), 20, "builtins.json");
    let failures = r.set_definitions(&set).unwrap();
    assert!(failures.is_empty(), "{failures:?}");
    let (from, to) = (input(&r, 0.25), input(&r, 0.75));
    let mut broken = Vec::new();
    for def in &set.definitions {
        let id = def.id.as_str();
        let drawn = match def.kind {
            DefinitionKind::Transition => {
                let step = transition_step(def, true, 0.5, &[]);
                r.run_transition(&from, &to, &step, 0.5, Precision::Float16)
            }
            _ => {
                let step = effect_step(def, "fx", &[]);
                r.run_effects(
                    &from,
                    None,
                    &[step],
                    0.5,
                    None,
                    (64, 36),
                    Precision::Float16,
                )
            }
        };
        let status = r.effects().status(def.kind, id);
        if !matches!(status, Some(Status::Ready)) || drawn.is_err() {
            broken.push(format!("{id}: {status:?} / {:?}", drawn.err()));
            continue;
        }
        assert!(
            r.effects().has_program(def.kind, id),
            "{id} drew without a native program"
        );
    }
    assert!(broken.is_empty(), "{}", broken.join("\n"));
}

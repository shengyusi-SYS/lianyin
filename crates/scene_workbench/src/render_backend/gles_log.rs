//! This unlit scene does not sample PBR's placeholder shadow arrays. Suppress
//! only their two known GL target guesses. Revisit this filter before adding
//! actual PBR shadow or probe sampling to the scene.
use bevy::{
    log::{
        BoxedFmtLayer,
        tracing::{
            Event, Metadata, Subscriber,
            field::{Field, Visit},
        },
        tracing_subscriber::{
            self, Layer,
            layer::{Context, Filter},
        },
    },
    prelude::App,
};
use std::fmt::Debug;

pub(super) fn fmt_layer(_: &mut App) -> Option<BoxedFmtLayer> {
    Some(Box::new(
        tracing_subscriber::fmt::Layer::default()
            .with_writer(std::io::stderr)
            .with_filter(PlaceholderArrayViews),
    ))
}

struct PlaceholderArrayViews;
impl<S: Subscriber> Filter<S> for PlaceholderArrayViews {
    fn enabled(&self, _: &Metadata<'_>, _: &Context<'_, S>) -> bool {
        true
    }

    fn event_enabled(&self, event: &Event<'_>, _: &Context<'_, S>) -> bool {
        let target = event.metadata().target();
        if target != "wgpu_hal::gles" && target != "log" {
            return true;
        }
        let mut fields = MessageFields {
            gles: target == "wgpu_hal::gles",
            placeholder_view: false,
        };
        // wgpu uses `log`; its target arrives as a field through LogTracer.
        event.record(&mut fields);
        !(fields.gles && fields.placeholder_view)
    }
}

struct MessageFields {
    gles: bool,
    placeholder_view: bool,
}
impl Visit for MessageFields {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "log.target" => self.gles = value == "wgpu_hal::gles",
            "message" => {
                self.placeholder_view = [
                    "wgpu-hal heuristics assumed that the view dimension will be equal to `D2` rather than `D2Array`.\n",
                    "wgpu-hal heuristics assumed that the view dimension will be equal to `Cube` rather than `CubeArray`.\n",
                ].iter().any(|prefix| value.starts_with(prefix));
            }
            _ => {}
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "message" {
            self.record_str(field, &format!("{value:?}"));
        }
    }
}

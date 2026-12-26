//! Scanning a QR code with the camera, in the app: a viewfinder shows what the camera sees, and
//! the first code in it is handed over. The camera is Android's (see `platform::camera`);
//! elsewhere there's nothing to scan with (`platform::can_scan`).

use almanac_i18n::t;
use freya::{elements::image::ImageHandle, prelude::*};

use crate::{theme::use_palette, widgets::*};

/// The side of the viewfinder.
const SIDE: f32 = 260.;

/// The camera, in a square, while it's on screen. `on_code` gets what the first code it sees
/// says, and the camera closes.
#[derive(PartialEq)]
pub struct Scanner {
    on_code: EventHandler<String>,
}

impl Scanner {
    pub fn new(on_code: impl Into<EventHandler<String>>) -> Self {
        Scanner {
            on_code: on_code.into(),
        }
    }
}

impl Component for Scanner {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let frame = use_state(|| None::<ImageHandle>);
        let error = use_state(|| None::<String>);
        #[cfg(target_os = "android")]
        {
            let on_code = self.on_code.clone();
            use_hook(move || watch(frame, error, on_code));
            use_drop(crate::platform::camera::close);
        }
        #[cfg(not(target_os = "android"))]
        let _ = &self.on_code;

        let inside = match (error.read().clone(), frame.read().clone()) {
            (Some(error), _) => rect()
                .width(Size::fill())
                .height(Size::fill())
                .center()
                .padding(24.)
                .child(small(error, p.text_muted))
                .into_element(),
            (None, Some(frame)) => image(frame)
                .width(Size::fill())
                .height(Size::fill())
                .aspect_ratio(AspectRatio::Max)
                .image_cover(ImageCover::Center)
                .sampling_mode(SamplingMode::Bilinear)
                .into_element(),
            (None, None) => rect()
                .width(Size::fill())
                .height(Size::fill())
                .center()
                .child(small(t!("opening-camera"), p.text_muted))
                .into_element(),
        };
        rect()
            .width(Size::px(SIDE))
            .height(Size::px(SIDE))
            .corner_radius(16.)
            .overflow(Overflow::Clip)
            .background(p.surface_alt)
            .border(Border::new().fill(p.accent).width(2.))
            .child(inside)
    }
}

/// Opens the camera and shows what it sees, until it sees a code.
#[cfg(target_os = "android")]
fn watch(
    mut frame: State<Option<ImageHandle>>,
    mut error: State<Option<String>>,
    on_code: EventHandler<String>,
) {
    use crate::platform::camera::{self, Seen};
    use freya::engine::prelude::AlphaType;
    use futures_util::StreamExt;

    let mut seen = camera::open();
    spawn(async move {
        while let Some(what) = seen.next().await {
            match what {
                Seen::Frame => {
                    if let Some(f) = camera::frame()
                        && let Some(handle) = ImageHandle::from_rgba(
                            f.width,
                            f.height,
                            f.rgba.into(),
                            AlphaType::Opaque,
                        )
                    {
                        frame.set(Some(handle));
                    }
                }
                Seen::Code(code) => {
                    camera::close();
                    on_code.call(code);
                    break;
                }
                Seen::Error(message) => error.set(Some(message)),
            }
        }
    });
}

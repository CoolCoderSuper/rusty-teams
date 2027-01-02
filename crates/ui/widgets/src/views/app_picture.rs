use std::collections::HashMap;
use std::sync::Arc;

use super::image_memory::bounded_resource;
use gpui_kit::*;
use image::{Frame, RgbaImage};

use super::avatar::square_avatar;
use crate::data::Directory;

/// How much of its square an icon without a background fills. One with a background fills all of it.
const ICON_PART: f32 = 8. / 9.;
/// Of 255. Less is a shadow.
const VISIBLE_ALPHA: u8 = 64;

/// Icons after `in_even_size`, `None` for one that stays as it is. The pictures they came from can
/// be freed.
#[derive(Default)]
struct EvenIcons(HashMap<Resource, Option<Arc<RenderImage>>>);

impl Global for EvenIcons {}

/// The icon of an app. Some come with a wide transparent margin, Word with half of its picture,
/// so what is seen is brought to the same size.
pub fn even_icon(icon: Resource) -> ImageSource {
    ImageSource::Custom(Arc::new(move |window, cx| {
        let known = cx.default_global::<EvenIcons>().0.get(&icon).cloned();
        if let Some(Some(even)) = known {
            return Some(Ok(even));
        }
        let picture = match bounded_resource(&icon, window, cx)? {
            Ok(picture) => picture,
            Err(error) => return Some(Err(error)),
        };
        if known.is_some() {
            return Some(Ok(picture));
        }
        let even = in_even_size(&picture).map(Arc::new);
        let icons = &mut cx.default_global::<EvenIcons>().0;
        icons.insert(icon.clone(), even.clone());
        Some(Ok(even.unwrap_or(picture)))
    }))
}

/// `None` for a picture that can stay as it is.
fn in_even_size(picture: &RenderImage) -> Option<RenderImage> {
    if picture.frame_count() != 1 {
        return None;
    }
    let size = picture.size(0);
    let (width, height) = (i32::from(size.width), i32::from(size.height));
    let pixels = picture.as_bytes(0)?;
    let (mut left, mut top, mut right, mut bottom) = (width, height, -1, -1);
    for (index, pixel) in pixels.chunks_exact(4).enumerate() {
        if pixel[3] >= VISIBLE_ALPHA {
            let (x, y) = (index as i32 % width, index as i32 / width);
            (left, right) = (left.min(x), right.max(x));
            (top, bottom) = (top.min(y), bottom.max(y));
        }
    }
    let seen = (right - left).max(bottom - top) + 1;
    if right < 0 || seen as f32 >= ICON_PART * width.max(height) as f32 {
        return None;
    }
    let side = (seen as f32 / ICON_PART).round() as i32;
    let first_x = (left + right + 1 - side) / 2;
    let first_y = (top + bottom + 1 - side) / 2;
    let even = RgbaImage::from_fn(side as u32, side as u32, |x, y| {
        let (x, y) = (first_x + x as i32, first_y + y as i32);
        if !(0..width).contains(&x) || !(0..height).contains(&y) {
            return image::Rgba([0; 4]);
        }
        let start = (y * width + x) as usize * 4;
        image::Rgba([0, 1, 2, 3].map(|channel| pixels[start + channel]))
    });
    Some(RenderImage::new(vec![Frame::new(even)]))
}

/// The icon of an app, or the initials of its name until it is there.
pub fn app_picture(directory: &Directory, name: &str, url: Option<&str>, size: f32) -> AnyElement {
    let (name, radius) = (name.to_owned(), (size / 5.).round());
    let initials = move || square_avatar(&name, &name, size, radius).into_any_element();
    let source = url.and_then(|url| {
        if teams_core::is_account_image_url(url) {
            Some(Resource::Path(directory.image(url)?.path.clone().into()))
        } else {
            Some(Resource::Uri(url.to_owned().into()))
        }
    });
    let Some(source) = source else {
        return initials();
    };
    div()
        .size(px(size))
        .flex_none()
        .rounded(px(radius))
        .overflow_hidden()
        .child(
            img(even_icon(source))
                .size_full()
                .object_fit(ObjectFit::Cover)
                .with_loading(initials.clone())
                .with_fallback(initials),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui_kit::RenderImage;
    use image::{Frame, Rgba, RgbaImage};

    use super::in_even_size;

    /// A square picture with a visible box in it.
    fn icon(side: u32, left: u32, top: u32, width: u32, height: u32) -> RenderImage {
        let pixels = RgbaImage::from_fn(side, side, |x, y| {
            let inside = (left..left + width).contains(&x) && (top..top + height).contains(&y);
            Rgba([10, 20, 30, if inside { 255 } else { 20 }])
        });
        RenderImage::new(vec![Frame::new(pixels)])
    }

    #[test]
    fn an_icon_with_a_wide_margin_is_as_large_as_the_others() {
        let even = in_even_size(&icon(192, 48, 60, 96, 72)).unwrap();
        assert_eq!(i32::from(even.size(0).width), 108);
        assert_eq!(i32::from(even.size(0).height), 108);
        let pixels = even.as_bytes(0).unwrap();
        let at = |x: usize, y: usize| pixels[(y * 108 + x) * 4 + 3];
        assert_eq!(
            [at(5, 54), at(6, 54), at(101, 54), at(102, 54)],
            [20, 255, 255, 20]
        );
        assert_eq!(
            [at(54, 17), at(54, 18), at(54, 89), at(54, 90)],
            [20, 255, 255, 20]
        );
    }

    #[test]
    fn an_icon_at_the_edge_of_its_picture_moves_to_the_middle() {
        let even = in_even_size(&icon(100, 0, 0, 40, 40)).unwrap();
        let pixels = even.as_bytes(0).unwrap();
        assert_eq!(i32::from(even.size(0).width), 45);
        assert_eq!(pixels[3], 0);
        assert_eq!(pixels[(22 * 45 + 22) * 4 + 3], 255);
    }

    #[test]
    fn an_icon_that_fills_its_picture_stays() {
        assert!(in_even_size(&icon(192, 0, 0, 192, 192)).is_none());
        assert!(in_even_size(&icon(192, 3, 3, 186, 186)).is_none());
        assert!(in_even_size(&icon(192, 0, 0, 0, 0)).is_none());
    }
}

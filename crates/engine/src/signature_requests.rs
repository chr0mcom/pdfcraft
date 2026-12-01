//! Requesting signatures from other people for an open document, through a provider program the
//! user configured (`pdfcraft-sigrequest`). The engine's part is the document: what is sent is
//! the document as Save would write it, edits included, and a document a signing service could not
//! read is refused up front with the reason.

use std::sync::Arc;

use pdfcraft_render::{PageInfo, PageRenderer, RenderConfig, RenderRequest, RenderedPage};
use pdfcraft_sigrequest::{Field, FieldRect};

use crate::{DocId, Session, guard};

pub use pdfcraft_sigrequest as provider;

/// How far a field may reach over the edge of the visible page area (in protocol points) before it
/// counts as outside: only rounding noise from the view's float maths.
const EDGE_TOLERANCE: f64 = 0.01;

/// One page's geometry in the terms the provider protocol uses for signature fields: the visible
/// page area (the CropBox inside the MediaBox) as a viewer shows it, after `/Rotate`, measured in
/// PDF points from its **bottom-left** corner with `y` up. Nothing of the page's own origin, its
/// CropBox offset or its rotation shows in these numbers: "left" is left and "up" is up on the screen.
#[derive(Clone, Debug, PartialEq)]
pub struct PageFrame {
    /// The page number, counted from 1.
    pub page: u32,
    /// Width of the visible area in protocol points.
    pub width: f64,
    /// Height of the visible area in protocol points.
    pub height: f64,
    /// The page's `/Rotate` (0, 90, 180 or 270), inherited values included.
    pub rotation: u16,
    /// The page in view space (points, `y` down, after `/Rotate`): what the page view and the text
    /// layer use. It differs from the protocol size only by `/UserUnit`.
    view_width: f64,
    view_height: f64,
}

impl PageFrame {
    /// The frame of page `page` (1-based) from what the renderer reports about it.
    pub fn from_info(page: u32, info: &PageInfo) -> PageFrame {
        let [x0, y0, x1, y1] = info.crop.map(f64::from);
        let rotation = match info.rotation % 360 {
            90 => 90,
            180 => 180,
            270 => 270,
            _ => 0,
        };
        let (view_width, view_height) = (f64::from(info.width).max(1e-6), f64::from(info.height).max(1e-6));
        // The visible area's width in user space is the crop's height when the page lies on its side.
        let user_width = if rotation % 180 == 90 { (y1 - y0).abs() } else { (x1 - x0).abs() };
        let k = user_width / view_width;
        PageFrame { page, width: view_width * k, height: view_height * k, rotation, view_width, view_height }
    }

    /// The page's size in view space (points after `/Rotate` and `/UserUnit`): what the page view draws and what
    /// the page picture is rendered from.
    pub fn view_size(&self) -> [f64; 2] {
        [self.view_width, self.view_height]
    }

    /// Protocol points per view point (1 unless the page has a `/UserUnit`).
    fn k(&self) -> f64 {
        self.width / self.view_width
    }

    /// A rectangle given by two opposite corners in view space (points, `y` down), as the field in the protocol frame.
    pub fn view_to_protocol(&self, a: [f64; 2], b: [f64; 2]) -> FieldRect {
        let k = self.k();
        let (left, right) = (a[0].min(b[0]), a[0].max(b[0]));
        let (top, bottom) = (a[1].min(b[1]), a[1].max(b[1]));
        FieldRect { x: left * k, y: (self.view_height - bottom) * k, width: (right - left) * k, height: (bottom - top) * k }
    }

    /// The inverse of [`Self::view_to_protocol`]: the field's corners in view space, as `[left, top, right, bottom]`.
    pub fn protocol_to_view(&self, rect: &FieldRect) -> [f64; 4] {
        let k = self.k();
        let (left, right) = (rect.x / k, (rect.x + rect.width) / k);
        let (bottom, top) = (self.view_height - rect.y / k, self.view_height - (rect.y + rect.height) / k);
        [left, top, right, bottom]
    }

    /// Whether `rect` lies inside the visible area.
    pub fn contains(&self, rect: &FieldRect) -> bool {
        rect.x >= -EDGE_TOLERANCE
            && rect.y >= -EDGE_TOLERANCE
            && rect.x + rect.width <= self.width + EDGE_TOLERANCE
            && rect.y + rect.height <= self.height + EDGE_TOLERANCE
    }

    /// `rect` moved, then shrunk if it is larger than the page, until it lies inside the visible area.
    pub fn keep_inside(&self, rect: FieldRect) -> FieldRect {
        let width = rect.width.min(self.width);
        let height = rect.height.min(self.height);
        FieldRect { x: rect.x.clamp(0.0, self.width - width), y: rect.y.clamp(0.0, self.height - height), width, height }
    }
}

/// A page as it sits on screen: where its top-left corner is and how many screen units one view
/// point takes. The page view, its zoom and its scrolling all reduce to these two things, so the
/// map from what the person points at to the protocol's frame is this and nothing else.
#[derive(Clone, Copy, Debug)]
pub struct PageView<'a> {
    pub frame: &'a PageFrame,
    /// Screen units per view point (the zoom).
    pub zoom: f64,
    /// The screen position of the page's top-left corner.
    pub origin: [f64; 2],
}

impl PageView<'_> {
    fn view_point(&self, p: [f64; 2]) -> [f64; 2] {
        [(p[0] - self.origin[0]) / self.zoom, (p[1] - self.origin[1]) / self.zoom]
    }

    /// The field the rectangle between two screen points makes, in the protocol's frame.
    pub fn screen_to_protocol(&self, a: [f64; 2], b: [f64; 2]) -> FieldRect {
        self.frame.view_to_protocol(self.view_point(a), self.view_point(b))
    }

    /// A field's corners on screen, as `[left, top, right, bottom]`.
    pub fn protocol_to_screen(&self, rect: &FieldRect) -> [f64; 4] {
        let [l, t, r, b] = self.frame.protocol_to_view(rect);
        [self.origin[0] + l * self.zoom, self.origin[1] + t * self.zoom, self.origin[0] + r * self.zoom, self.origin[1] + b * self.zoom]
    }
}

/// A page of a document to be sent, drawn for the placement step. Holds the bytes that go to the
/// provider, so what the person points at is what the signers receive.
#[derive(Clone)]
pub struct PageSource {
    bytes: Arc<Vec<u8>>,
    config: RenderConfig,
}

impl std::fmt::Debug for PageSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageSource").field("bytes", &self.bytes.len()).finish()
    }
}

impl PageSource {
    /// Page `page` (0-based) at `scale` pixels per point, on this thread.
    pub fn render(&self, page: usize, scale: f32) -> Result<RenderedPage, String> {
        if !scale.is_finite() || scale <= 0.0 {
            return Err("the page scale must be finite and positive".into());
        }
        guard(|| {
            let mut renderer = PageRenderer::new(self.bytes.clone(), self.config.clone());
            let out = renderer.render(RenderRequest { page, scale, ..Default::default() });
            match &out.error {
                Some(e) => Err(e.clone()),
                None => Ok(out),
            }
        })?
    }
}

/// Checks `fields` against the pages of the document and fills in each field's page rotation.
///
/// A field on a page the document does not have, one whose stated rotation is not the page's, or
/// one that reaches outside the visible page area is refused with the field's number and the reason.
pub fn complete_fields(fields: &mut [Field], pages: &[PageFrame]) -> Result<(), String> {
    for (i, field) in fields.iter_mut().enumerate() {
        let n = i + 1;
        let frame = usize::try_from(field.page)
            .ok()
            .and_then(|p| p.checked_sub(1))
            .and_then(|p| pages.get(p))
            .ok_or_else(|| format!("field {n}: the document has no page {} (it has {})", field.page, pages.len()))?;
        if field.page_rotation != 0 && field.page_rotation != frame.rotation {
            return Err(format!("field {n}: page {} is turned {} degrees, not {}", field.page, frame.rotation, field.page_rotation));
        }
        field.page_rotation = frame.rotation;
        if !frame.contains(&field.rect) {
            return Err(format!(
                "field {n}: the rectangle reaches outside page {}, which is {:.0} by {:.0} points as shown",
                field.page, frame.width, frame.height
            ));
        }
    }
    Ok(())
}

/// A document ready to be sent for signature.
#[derive(Clone, Debug)]
pub struct DocumentToSend {
    /// The document's name, as its tab shows it.
    pub name: String,
    /// A proposed title for the request: the name without `.pdf`.
    pub title: String,
    /// The bytes Save would write now.
    pub bytes: Arc<Vec<u8>>,
    /// Each page's visible area in the protocol's frame, for placing signature fields.
    pub pages: Vec<PageFrame>,
    /// Draws a page of `bytes` for the placement step.
    pub source: PageSource,
}

/// The request title proposed for a document named `name`.
pub fn default_title(name: &str) -> String {
    let trimmed = name.trim();
    let stem = trimmed
        .len()
        .checked_sub(4)
        .filter(|&at| trimmed.is_char_boundary(at) && trimmed[at..].eq_ignore_ascii_case(".pdf"))
        .map_or(trimmed, |at| &trimmed[..at]);
    let title: String = stem.chars().filter(|c| !c.is_control()).take(provider::MAX_TITLE_CHARS).collect();
    if title.trim().is_empty() { "Document".to_owned() } else { title }
}

impl Session {
    /// The document `id` as it would go to a provider. Refused, with a reason fit for the user,
    /// when it is not open or is protected by a password (a signing service can't read those).
    pub fn signature_request_document(&self, id: DocId) -> Result<DocumentToSend, String> {
        let doc = self.get(id).ok_or("There is no such document.")?;
        if doc.security_summary().is_some() {
            return Err("This document is protected. Remove its password protection first: a signing service can't read a protected file.".into());
        }
        let bytes = self.save_bytes(id).map_err(|e| format!("The document could not be prepared for sending: {e}"))?;
        let pages = doc.info.pages.iter().enumerate().map(|(i, info)| PageFrame::from_info(i as u32 + 1, info)).collect();
        let source = PageSource { bytes: bytes.clone(), config: doc.config.clone() };
        Ok(DocumentToSend { name: doc.name.clone(), title: default_title(&doc.name), bytes, pages, source })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_proposed_title_is_the_name_without_its_extension() {
        assert_eq!(default_title("Lease agreement.PDF"), "Lease agreement");
        assert_eq!(default_title("notes"), "notes");
        assert_eq!(default_title(".pdf"), "Document");
        assert_eq!(default_title("ü.pdf"), "ü");
    }

    #[test]
    fn an_open_document_goes_out_as_a_pdf_and_a_missing_one_is_refused() {
        let mut session = Session::new();
        let bytes = session.create_from_text("Agreement", "Sign here").unwrap();
        let id = session.open_new("agreement.pdf", bytes).unwrap();
        let doc = session.signature_request_document(id).unwrap();
        assert!(doc.bytes.starts_with(b"%PDF-"));
        assert_eq!(doc.title, "agreement");
        assert!(session.signature_request_document(DocId(999)).is_err());
    }

    #[test]
    fn a_protected_document_is_refused_with_the_reason() {
        let mut session = Session::new();
        let bytes = session.create_from_text("Secret", "text").unwrap();
        let id = session.open_new("secret.pdf", bytes).unwrap();
        let protection = crate::Protection { open_password: Some("open".into()), permissions_password: Some("owner".into()), ..Default::default() };
        session.apply(id, crate::Edit::Protect(protection)).unwrap();
        assert!(session.get(id).unwrap().security_summary().is_some(), "the protection is pending");
        let reason = session.signature_request_document(id).unwrap_err();
        assert!(reason.contains("protected"), "{reason}");
    }
}

#[cfg(test)]
mod field_tests {
    use super::*;

    /// A document with one page described by `page` (extra page-dictionary entries) under a Pages
    /// node that may carry `pages_extra` (inherited entries), as a session sees it.
    fn frame_of(page: &str, pages_extra: &str) -> PageFrame {
        let bytes = pdfcraft_testkit::Pdf::new()
            .obj("<< /Type /Catalog /Pages 2 0 R >>")
            .obj(format!("<< /Type /Pages /Kids [3 0 R] /Count 1 {pages_extra} >>"))
            .obj(format!("<< /Type /Page /Parent 2 0 R {page} >>"))
            .build();
        let mut session = Session::new();
        let id = session.open_new("t.pdf", Arc::new(bytes)).unwrap();
        session.signature_request_document(id).unwrap().pages.remove(0)
    }

    const PAGES: [(&str, &str); 6] = [
        ("/MediaBox [0 0 200 300]", ""),
        ("/MediaBox [0 0 200 300] /Rotate 90", ""),
        ("/MediaBox [0 0 200 300]", "/Rotate 270"),
        ("/MediaBox [100 100 300 400] /Rotate 180", ""),
        ("/MediaBox [0 0 400 600] /CropBox [50 60 250 360]", ""),
        ("/MediaBox [0 0 400 600] /CropBox [50 60 250 360] /Rotate 90", ""),
    ];

    fn frames() -> Vec<PageFrame> {
        PAGES.iter().map(|(p, e)| frame_of(p, e)).collect()
    }

    #[test]
    fn the_visible_area_is_what_a_viewer_shows_whatever_the_page_boxes_and_rotation() {
        let f = frames();
        assert_eq!((f[0].width, f[0].height, f[0].rotation), (200.0, 300.0, 0));
        assert!(f[1].width > f[1].height, "a page on its side is wider than tall");
        assert_eq!((f[1].width, f[1].height, f[1].rotation), (300.0, 200.0, 90));
        assert_eq!((f[2].width, f[2].height, f[2].rotation), (300.0, 200.0, 270), "a rotation set on the Pages node is inherited");
        assert_eq!((f[3].width, f[3].height), (200.0, 300.0), "a media box that starts at 100 100 is as big as its size says");
        assert_eq!((f[4].width, f[4].height), (200.0, 300.0), "the crop box is the visible area, not the media box");
        assert_eq!((f[5].width, f[5].height, f[5].rotation), (300.0, 200.0, 90));
    }

    #[test]
    fn a_field_dragged_towards_the_top_left_stays_above_and_left_of_one_towards_the_bottom_right() {
        for frame in frames() {
            for zoom in [0.4, 1.0, 2.5] {
                let view = PageView { frame: &frame, zoom, origin: [37.0, 12.0] };
                let size = [frame.width * zoom, frame.height * zoom];
                let at = |fx: f64, fy: f64| {
                    let (x, y) = (view.origin[0] + size[0] * fx, view.origin[1] + size[1] * fy);
                    view.screen_to_protocol([x, y], [x + 30.0 * zoom, y + 12.0 * zoom])
                };
                let (top_left, bottom_right) = (at(0.1, 0.1), at(0.6, 0.7));
                assert!(top_left.x < bottom_right.x, "left stays left (rotation {}, zoom {zoom})", frame.rotation);
                assert!(top_left.y > bottom_right.y, "up stays up: the protocol's y grows upwards (rotation {}, zoom {zoom})", frame.rotation);
            }
        }
    }

    #[test]
    fn a_field_inside_the_page_on_screen_is_inside_it_in_the_protocol_at_any_zoom_and_scroll() {
        for frame in frames() {
            for zoom in [0.25, 1.0, 3.0] {
                for origin in [[0.0, 0.0], [-500.0, -80.0], [210.0, 40.0]] {
                    let view = PageView { frame: &frame, zoom, origin };
                    let (w, h) = (frame.width * zoom, frame.height * zoom);
                    let inside = view.screen_to_protocol([origin[0] + w * 0.2, origin[1] + h * 0.3], [origin[0] + w * 0.9, origin[1] + h * 0.95]);
                    assert!(frame.contains(&inside), "{inside:?} on {frame:?} at zoom {zoom}");
                    let beyond = view.screen_to_protocol([origin[0] + w * 0.5, origin[1] + h * 0.5], [origin[0] + w * 1.2, origin[1] + h * 0.6]);
                    assert!(!frame.contains(&beyond), "a rectangle that sticks out is outside");
                }
            }
        }
    }

    #[test]
    fn view_to_page_and_back_agrees() {
        for frame in frames() {
            for zoom in [0.3, 1.0, 2.0, 4.0] {
                let view = PageView { frame: &frame, zoom, origin: [15.0, 90.0] };
                let (a, b) = ([60.0 * zoom + 15.0, 40.0 * zoom + 90.0], [150.0 * zoom + 15.0, 100.0 * zoom + 90.0]);
                let back = view.protocol_to_screen(&view.screen_to_protocol(a, b));
                for (got, want) in back.iter().zip([a[0], a[1], b[0], b[1]]) {
                    assert!((got - want).abs() < 1e-6, "{back:?} vs {a:?} {b:?}");
                }
            }
        }
    }

    #[test]
    fn the_pages_own_origin_and_crop_offset_never_show_in_the_protocol() {
        let f = frames();
        // The same drag on the page whose media box starts at 100 100 (rotated 180) and on the plain one.
        let corner = |frame: &PageFrame| {
            let view = PageView { frame, zoom: 1.0, origin: [0.0, 0.0] };
            // The top-left corner of what is shown, 50 by 20 points.
            view.screen_to_protocol([0.0, 0.0], [50.0, 20.0])
        };
        for frame in [&f[0], &f[3], &f[4]] {
            let r = corner(frame);
            assert_eq!((r.x, r.width, r.height), (0.0, 50.0, 20.0));
            assert!((r.y - (frame.height - 20.0)).abs() < 1e-9, "the top edge is at the page's height, not at its box offsets: {r:?}");
        }
    }

    #[test]
    fn a_page_with_a_user_unit_counts_in_user_space_units() {
        // A view point is UserUnit user-space units wide; the protocol counts the user-space units.
        let info = PageInfo { width: 400.0, height: 600.0, label: "1".into(), crop: [0.0, 0.0, 200.0, 300.0], rotation: 0 };
        let frame = PageFrame::from_info(1, &info);
        assert_eq!((frame.width, frame.height), (200.0, 300.0));
        let r = frame.view_to_protocol([0.0, 0.0], [400.0, 600.0]);
        assert!(frame.contains(&r) && (r.width - 200.0).abs() < 1e-9, "{r:?}");
    }

    #[test]
    fn keeping_a_field_inside_moves_it_before_it_shrinks_it() {
        let frame = &frames()[0];
        let moved = frame.keep_inside(FieldRect { x: 180.0, y: -5.0, width: 50.0, height: 20.0 });
        assert!(frame.contains(&moved) && moved.width == 50.0 && moved.height == 20.0, "{moved:?}");
        let shrunk = frame.keep_inside(FieldRect { x: 10.0, y: 10.0, width: 900.0, height: 20.0 });
        assert!(frame.contains(&shrunk) && shrunk.width == frame.width, "{shrunk:?}");
    }

    #[test]
    fn fields_are_checked_against_the_pages_and_given_their_rotation() {
        let pages = frames();
        let field = |page: u32, x: f64, rotation: u16| Field::signature(0, page, FieldRect { x, y: 10.0, width: 100.0, height: 40.0 }, rotation);
        let mut ok = [field(2, 150.0, 0)];
        complete_fields(&mut ok, &pages).unwrap();
        assert_eq!(ok[0].page_rotation, 90, "the page's turn is filled in, the caller need not know it");
        assert!(complete_fields(&mut [field(9, 0.0, 0)], &pages).unwrap_err().contains("no page 9"));
        assert!(complete_fields(&mut [field(1, 150.0, 0)], &pages).unwrap_err().contains("outside"), "page 1 is 200 wide");
        assert!(complete_fields(&mut [field(2, 0.0, 180)], &pages).unwrap_err().contains("turned 90"));
    }
}

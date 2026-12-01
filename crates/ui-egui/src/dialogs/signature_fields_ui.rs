//! The placement step of "Request signatures…": where each signer signs.
//!
//! The person picks a signer, draws a rectangle on a page (or presses *Add field*), then moves, resizes
//! and deletes fields. Everything a drag does is also possible from the keyboard: a field is a focus stop,
//! the arrow keys move it, Alt with the arrows resizes it, Delete removes it. Each field says whose it is
//! in text (the signer's number and name), and signers differ in outline pattern as well as in colour.
//!
//! Fields are kept in the protocol's frame (`pdfcraft_engine::signature_requests::PageFrame`): points on the
//! visible page, origin bottom-left, `y` up, whatever the page's rotation, CropBox or zoom. This file draws
//! them and turns pointer positions into that frame; the maths lives in the engine, where it is tested
//! without a window.

use std::collections::{HashMap, HashSet};

use craft::behavior::intent::{Granularity, Intent, NavMove};
use craft::behavior::press::PressPhase;
use craft::behavior::{CursorIcon, HitLevel, HitPriority, Metrics, PartKey, Sense};
use craft::host::queue::{JobQueue, Priority};
use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::contract::{
    Access, Bind, Common, Component, Cx, Entry, Focus as _, Input, MeasureCx, Name, PaintUi, PartsCx, Pointer as _, Props as _, Role, Show as _,
    ShowContainer as _,
};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::Row;
use craft::ui::notices::{Notice, NoticeLayout};
use craft::ui::primitives::{Dashes, HAlign, PaintShape, StrokeWidth, TextRun};
use craft::ui::runtime::focus::{FocusTarget, KeyUse};
use craft::ui::style::{ComponentStyle, Flags, FocusLook, StyleColor, StyleCx, TypeRole};
use egui::{CornerRadius, Pos2, Rect, TextureHandle, Ui, Vec2, pos2, vec2};
use pdfcraft_engine::signature_requests::provider::{self, Description, FIELD_SIGNATURE, Field, FieldRect};
use pdfcraft_engine::signature_requests::{DocumentToSend, PageFrame, PageView};

/// The size of a field added with *Add field*, in protocol points (a signature's usual room).
const DEFAULT_SIZE: [f64; 2] = [160.0, 48.0];
/// The smallest a field gets, in protocol points.
const MIN_SIZE: [f64; 2] = [24.0, 12.0];
/// The size of the resize handle, on screen.
const HANDLE: f32 = 14.0;
/// The room a keyboard step moves or resizes by, in protocol points; Shift takes the large one.
const STEP: f64 = 1.0;
const BIG_STEP: f64 = 10.0;
/// The zoom steps of the page, as factors of the page's own size.
const ZOOMS: [f32; 9] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0];

// ---- editing fields: what a drag, a key or a button does, without a window ------------------------------

/// The rectangle of a field added without dragging: the default size, centred on the visible page.
pub(crate) fn default_rect(frame: &PageFrame) -> FieldRect {
    let (w, h) = (DEFAULT_SIZE[0].min(frame.width), DEFAULT_SIZE[1].min(frame.height));
    frame.keep_inside(FieldRect { x: (frame.width - w) / 2.0, y: (frame.height - h) / 2.0, width: w, height: h })
}

/// `rect` made at least the smallest size (growing right and down, so the top-left corner stays) and inside the page.
pub(crate) fn settled(frame: &PageFrame, rect: FieldRect) -> FieldRect {
    let width = rect.width.max(MIN_SIZE[0].min(frame.width));
    let height = rect.height.max(MIN_SIZE[1].min(frame.height));
    // The top edge stays where it was when the height grows.
    let top = rect.y + rect.height;
    frame.keep_inside(FieldRect { x: rect.x, y: top - height, width, height })
}

/// Moves the field by `(dx, dy)` protocol points (`dy` up), keeping it on the page.
pub(crate) fn nudge(frame: &PageFrame, rect: FieldRect, dx: f64, dy: f64) -> FieldRect {
    frame.keep_inside(FieldRect { x: rect.x + dx, y: rect.y + dy, ..rect })
}

/// Moves the bottom-right corner by `(dx, dy)` (`dy` up, so a negative `dy` makes the field taller), the top-left corner staying.
pub(crate) fn resize_by(frame: &PageFrame, rect: FieldRect, dx: f64, dy: f64) -> FieldRect {
    let top = rect.y + rect.height;
    let width = (rect.width + dx).max(MIN_SIZE[0].min(frame.width));
    let height = (rect.height - dy).max(MIN_SIZE[1].min(frame.height));
    // Never past the page edge: the corner stops there rather than the field jumping back.
    let width = width.min(frame.width - rect.x).max(MIN_SIZE[0].min(frame.width));
    let height = height.min(top).max(MIN_SIZE[1].min(frame.height));
    frame.keep_inside(FieldRect { x: rect.x, y: top - height, width, height })
}

/// What removing signer `removed` does to the fields: its fields go and the later signers move up one.
pub(crate) fn after_removing_signer(fields: &mut Vec<Field>, removed: usize) {
    fields.retain(|f| f.signer != removed);
    for f in fields.iter_mut().filter(|f| f.signer > removed) {
        f.signer -= 1;
    }
}

/// The signers (0-based) with no field, for the warning before sending.
pub(crate) fn without_field(fields: &[Field], signers: usize) -> Vec<usize> {
    (0..signers).filter(|s| !fields.iter().any(|f| f.signer == *s)).collect()
}

// ---- the step ---------------------------------------------------------------------------------------

/// What the person is doing in the placement step; the fields themselves live in the dialog's draft.
pub(crate) struct Placement {
    /// The page shown, 0-based.
    pub(crate) page: usize,
    /// Screen points per page point; `None` fits the page to the width.
    zoom: Option<f32>,
    /// The signer new fields are for.
    pub(crate) signer: usize,
    /// The field type new fields get (an index into the provider's `field_types`).
    kind: usize,
    pub(crate) selected: Option<usize>,
    /// What the last change was, for the live region.
    message: Option<(Tone, String)>,
    /// Where a rectangle being drawn started, on screen.
    drawing: Option<Pos2>,
    /// Where the pointer is while a rectangle is being drawn.
    drawing_to: Option<Pos2>,
    /// The field to take keyboard focus on the next pass.
    focus: Option<usize>,
    renders: JobQueue<PictureKey, Result<egui::ColorImage, String>>,
    pictures: HashMap<PictureKey, TextureHandle>,
    failed: HashSet<PictureKey>,
}

/// A page picture: the page and the render scale in thousandths.
type PictureKey = (usize, u32);

impl Placement {
    pub(crate) fn new(renders: JobQueue<PictureKey, Result<egui::ColorImage, String>>) -> Self {
        Placement {
            page: 0,
            zoom: None,
            signer: 0,
            kind: 0,
            selected: None,
            message: None,
            drawing: None,
            drawing_to: None,
            focus: None,
            renders,
            pictures: HashMap::new(),
            failed: HashSet::new(),
        }
    }

    fn say(&mut self, tone: Tone, message: String) {
        self.message = Some((tone, message));
    }

    /// The picture of the page at `scale` screen pixels per page point, or `None` while it is drawn.
    fn picture(&mut self, ctx: &egui::Context, document: &DocumentToSend, scale: f32) -> Option<&TextureHandle> {
        while let Some(done) = self.renders.try_recv() {
            match done.result {
                Ok(image) => {
                    self.pictures.insert(done.key, ctx.load_texture("signature-fields-page", image, egui::TextureOptions::LINEAR));
                }
                Err(_) => {
                    self.failed.insert(done.key);
                }
            }
        }
        let key = (self.page, (scale * 1000.0) as u32);
        if !self.pictures.contains_key(&key) && !self.failed.contains(&key) && !self.renders.contains(&key) {
            let (source, page) = (document.source.clone(), self.page);
            self.renders.submit(key, Priority::VISIBLE, move |cancel| {
                if cancel.is_cancelled() {
                    return Err("cancelled".to_owned());
                }
                let out = source.render(page, scale)?;
                Ok(crate::canvas::texture_image([out.width as usize, out.height as usize], out.rgba))
            });
        }
        // Another zoom of this page, meanwhile: stretched, never a blank.
        self.pictures.retain(|k, _| k.0 == self.page);
        self.pictures.get(&key).or_else(|| self.pictures.values().next())
    }
}

/// What the step asks of the dialog.
#[derive(Default)]
pub(crate) struct StepOutput {
    /// Back to the recipients.
    pub(crate) back: bool,
}

/// The signer's name as the fields show it: the typed name, or its number while none is typed.
pub(crate) fn signer_name(names: &[String], signer: usize) -> String {
    match names.get(signer).map(|n| n.trim()).filter(|n| !n.is_empty()) {
        Some(name) => name.to_owned(),
        None => crate::i18n::fmt(tl!("Recipient {n}"), &[("n", &(signer + 1).to_string())]),
    }
}

/// The accessible name of a field: whose it is, which page, and which of that signer's fields it is.
fn field_label(names: &[String], fields: &[Field], index: usize) -> String {
    let f = &fields[index];
    let nth = fields[..=index].iter().filter(|g| g.signer == f.signer).count();
    crate::i18n::fmt(
        tl!("Signature field {nth} for {name}, page {page}"),
        &[("nth", &nth.to_string()), ("name", &signer_name(names, f.signer)), ("page", &f.page.to_string())],
    )
}

/// Draws the step and applies what the person does. `names` are the recipients' typed names, in order.
pub(crate) fn show(
    ui: &mut Ui,
    placement: &mut Placement,
    fields: &mut Vec<Field>,
    names: &[String],
    document: &DocumentToSend,
    description: &Description,
) -> StepOutput {
    let mut out = StepOutput::default();
    let pages = document.pages.len();
    placement.page = placement.page.min(pages.saturating_sub(1));
    placement.signer = placement.signer.min(names.len().saturating_sub(1));
    let Some(frame) = document.pages.get(placement.page) else { return out };
    let kinds = &description.capabilities.field_types;
    placement.kind = placement.kind.min(kinds.len().saturating_sub(1));
    // Only a type the provider lists is ever offered; the first one when it lists several.
    let kind = kinds.get(placement.kind).cloned().unwrap_or_else(|| FIELD_SIGNATURE.to_owned());
    let turned = frame.rotation != 0 && !description.capabilities.rotated_page_fields;

    if Button::new(tl!("Back to recipients").to_string()).show(ui).clicked() {
        out.back = true;
    }
    Text::new(
        tl!("Draw a rectangle where a person signs, or press Add field. Drag a field to move it, or select it and use the arrow keys; hold Alt with the arrow keys to resize it; press Delete to remove it.")
            .to_string(),
    )
    .role(TypeRole::Caption)
    .shade(Shade::Muted)
    .show(ui);

    // Signer and field-type choice.
    Row::new().show(ui, |ui, _| {
        if names.len() > 1 && Button::new(tl!("Previous signer").to_string()).show(ui).clicked() {
            placement.signer = (placement.signer + names.len() - 1) % names.len();
        }
        let (count, name) = (fields.iter().filter(|f| f.signer == placement.signer).count(), signer_name(names, placement.signer));
        Text::new(crate::i18n::fmt(
            tl!("Fields for signer {n} of {total}: {name} ({count} placed)"),
            &[("n", &(placement.signer + 1).to_string()), ("total", &names.len().to_string()), ("name", &name), ("count", &count.to_string())],
        ))
        .show(ui);
        if names.len() > 1 && Button::new(tl!("Next signer").to_string()).show(ui).clicked() {
            placement.signer = (placement.signer + 1) % names.len();
        }
    });
    if kinds.len() > 1 {
        let entries: Vec<Entry<usize>> = kinds.iter().enumerate().map(|(i, k)| Entry::new(i, k.clone())).collect();
        let mut chosen = placement.kind;
        craft::ui::choice::Segmented::new(tl!("Field type"), Bind::bound(&mut chosen), &entries).show(ui);
        placement.kind = chosen;
    }

    // Page, zoom, add and remove.
    let ppp = ui.ctx().pixels_per_point();
    let avail = ui.available_width().max(200.0);
    // The page area is about half the window high, and the page fits it whole until the person zooms.
    let area_height = (ui.ctx().content_rect().height() * 0.5).clamp(300.0, 640.0);
    let fit = ((avail - 24.0) / frame.view_size()[0] as f32).min((area_height - 12.0) / frame.view_size()[1] as f32);
    let zoom = placement.zoom.unwrap_or(fit).clamp(0.1, 6.0);
    Row::new().show(ui, |ui, _| {
        if pages > 1 && Button::new(tl!("Previous page").to_string()).show(ui).clicked() {
            placement.page = placement.page.saturating_sub(1);
            placement.selected = None;
            placement.message = None;
        }
        Text::new(crate::i18n::fmt(tl!("Page {page} of {pages}"), &[("page", &(placement.page + 1).to_string()), ("pages", &pages.to_string())]))
            .show(ui);
        if pages > 1 && Button::new(tl!("Next page").to_string()).show(ui).clicked() {
            placement.page = (placement.page + 1).min(pages - 1);
            placement.selected = None;
            placement.message = None;
        }
        if Button::new(tl!("Zoom out").to_string()).show(ui).clicked() {
            placement.zoom = ZOOMS.iter().rev().copied().find(|z| *z < zoom - 0.01).or(Some(ZOOMS[0]));
        }
        if Button::new(tl!("Zoom in").to_string()).show(ui).clicked() {
            placement.zoom = ZOOMS.iter().copied().find(|z| *z > zoom + 0.01).or(Some(ZOOMS[ZOOMS.len() - 1]));
        }
        if Button::new(tl!("Fit page").to_string()).show(ui).clicked() {
            placement.zoom = None;
        }
    });
    Row::new().show(ui, |ui, _| {
        if Button::new(tl!("Add field").to_string()).show(ui).clicked() && !turned {
            let rect = default_rect(frame);
            add(placement, fields, names, frame, &kind, rect);
        }
        let selected = placement.selected.filter(|i| *i < fields.len());
        if Button::new(tl!("Delete selected field").to_string()).enabled(selected.is_some()).show(ui).clicked()
            && let Some(i) = selected
        {
            remove(placement, fields, names, i);
        }
    });
    if turned {
        Notice::new(
            Tone::Warn,
            crate::i18n::fmt(
                tl!("This page is turned. {provider} can't place signature fields on turned pages: choose another page."),
                &[("provider", description.label())],
            ),
        )
        .layout(NoticeLayout::Inline)
        .show(ui);
    }
    if let Some((tone, message)) = &placement.message {
        Notice::new(*tone, message.clone()).layout(NoticeLayout::Inline).show(ui);
    }

    // The page.
    let size = vec2((frame.view_size()[0] as f32 * zoom).max(1.0), (frame.view_size()[1] as f32 * zoom).max(1.0));
    egui::ScrollArea::both().max_height(area_height).auto_shrink([false, true]).show(ui, |ui| {
        page_canvas(ui, placement, fields, names, document, frame, &kind, turned, zoom, size, ppp);
    });
    out
}

fn add(placement: &mut Placement, fields: &mut Vec<Field>, names: &[String], frame: &PageFrame, kind: &str, rect: FieldRect) {
    if fields.len() >= provider::MAX_FIELDS {
        placement.say(Tone::Bad, crate::i18n::fmt(tl!("A request takes at most {max} fields."), &[("max", &provider::MAX_FIELDS.to_string())]));
        return;
    }
    fields.push(Field {
        signer: placement.signer,
        kind: kind.to_owned(),
        page: frame.page,
        rect: settled(frame, rect),
        page_rotation: frame.rotation,
    });
    let at = fields.len() - 1;
    placement.selected = Some(at);
    placement.focus = Some(at);
    placement.say(
        Tone::Good,
        crate::i18n::fmt(
            tl!("Added a signature field for {name} on page {page}. It is selected: arrow keys move it."),
            &[("name", &signer_name(names, placement.signer)), ("page", &frame.page.to_string())],
        ),
    );
}

fn remove(placement: &mut Placement, fields: &mut Vec<Field>, names: &[String], index: usize) {
    if index >= fields.len() {
        return;
    }
    let gone = fields.remove(index);
    // Focus goes to the field now at that place, or the one before it, so the keyboard is not left on nothing.
    let on_page: Vec<usize> = (0..fields.len()).filter(|i| fields[*i].page == gone.page).collect();
    let next = on_page.iter().copied().find(|i| *i >= index).or_else(|| on_page.last().copied());
    placement.selected = next;
    placement.focus = next;
    placement.say(
        Tone::Neutral,
        crate::i18n::fmt(
            tl!("Removed a field of {name} on page {page}."),
            &[("name", &signer_name(names, gone.signer)), ("page", &gone.page.to_string())],
        ),
    );
}

/// The part that draws and senses the page: a press and drag on it draws a new field.
const PAGE: PartKey = PartKey::new("page");
/// One field of the page (its index among all fields is the part's index): a focus stop, dragged to move.
const FIELD: PartKey = PartKey::new("field");
/// The resize handle at a field's bottom-right corner (dragged; the keyboard resizes with Alt and the arrows).
const CORNER: PartKey = PartKey::new("corner");

/// The look of [`FieldCanvas`], all from theme tokens.
#[derive(Clone, Debug, PartialEq, ComponentStyle)]
#[non_exhaustive]
pub(crate) struct FieldCanvasStyle {
    #[style(metrics)]
    metrics: Metrics,
    #[style(focus)]
    focus: FocusLook,
    /// One colour per signer, cycled; the outline pattern differs as well, so colour is never the only signal.
    signers: [StyleColor; 6],
    /// The name chip on a field: the plate and its text.
    chip: StyleColor,
    chip_text: StyleColor,
    /// The page's edge, and the text while the picture is still being drawn.
    edge: StyleColor,
    waiting: StyleColor,
    paper: StyleColor,
}

/// The outline pattern of a signer's fields: solid, long dashes, dots, dash and dot.
fn pattern(signer: usize) -> Option<Dashes> {
    [None, Some(Dashes::new(9.0, 5.0)), Some(Dashes::new(2.0, 4.0)), Some(Dashes::new(12.0, 3.0))][signer % 4]
}

/// The page picture with the fields over it. Each field is its own focus stop (Tab visits them in order); the arrow
/// keys move the focused one, Alt with them resizes it, Delete removes it; dragging does the same with the pointer, and
/// a drag on the bare page draws a new one. The rectangles are kept in the protocol's frame; this component only turns
/// pointer positions and key steps into that frame through `PageView` and the editing functions above.
#[derive(Component, craft::ui::contract::Props)]
#[component(content_painter)]
struct FieldCanvas<'a> {
    #[common]
    common: Common,
    placement: &'a mut Placement,
    fields: &'a mut Vec<Field>,
    names: &'a [String],
    frame: &'a PageFrame,
    kind: &'a str,
    texture: Option<egui::TextureId>,
    zoom: f64,
    /// A page the provider takes no fields on: shown, not editable.
    turned: bool,
    /// The fields whose parts `parts` declared this pass: the only ones a part may be read for.
    declared: Vec<usize>,
}

impl FieldCanvas<'_> {
    fn on_page(&self) -> Vec<usize> {
        (0..self.fields.len()).filter(|i| self.fields[*i].page == self.frame.page).collect()
    }

    fn view(&self, origin: Pos2) -> PageView<'_> {
        PageView { frame: self.frame, zoom: self.zoom, origin: [f64::from(origin.x), f64::from(origin.y)] }
    }
}

impl Component for FieldCanvas<'_> {
    const ROLE: Role = Role::GROUP;
    const OVERLAYS: bool = false;
    const KEYS: KeyUse = KeyUse::of(Input::Pointer).with_moves().with_deletes().with_value(true);
    type Style = FieldCanvasStyle;
    type Output = egui::Response;

    fn style(cx: &StyleCx<'_>, _: FieldCanvasStyleKey) -> FieldCanvasStyle {
        let colors = &cx.tokens.color;
        FieldCanvasStyle {
            metrics: Metrics::new(),
            focus: cx.focus_look(),
            signers: [
                cx.color(colors.accent.solid),
                cx.tone(Tone::Warn),
                cx.tone(Tone::Bad),
                cx.tone(Tone::Good),
                cx.color(colors.text.normal),
                cx.color(colors.text.muted),
            ],
            chip: cx.color(colors.surface.sunken),
            chip_text: cx.color(colors.text.normal),
            edge: cx.color(colors.line.border),
            waiting: cx.color(colors.text.muted),
            paper: cx.color(craft::theme::Rgba::WHITE),
        }
    }

    fn measure(&mut self, _: &MeasureCx<'_, Self>) -> Vec2 {
        Vec2::ZERO
    }

    fn sense(&self) -> Sense {
        Sense::HOVER
    }

    fn parts(&mut self, rect: Rect, cx: &mut PartsCx<'_, Self>) {
        if !self.turned {
            cx.part(PAGE, rect).sense(Sense::CLICK | Sense::DRAG).cursor(CursorIcon::Crosshair).pointer_only("Add field draws one without dragging");
        }
        self.declared = self.on_page();
        let view = self.view(rect.min);
        for i in self.declared.clone() {
            let [l, t, r, b] = view.protocol_to_screen(&self.fields[i].rect);
            let field = Rect::from_min_max(pos2(l as f32, t as f32), pos2(r as f32, b as f32));
            let part = cx
                .part(FIELD.at(i as u64), field)
                .sense(Sense::CLICK | Sense::DRAG | Sense::FOCUS | Sense::TAKE_FOCUS)
                .focusable()
                .cursor(CursorIcon::Grab);
            if self.placement.selected == Some(i) {
                part.flags(Flags::SELECTED).selected();
            }
            cx.part(CORNER.at(i as u64), Rect::from_center_size(field.right_bottom(), vec2(HANDLE.max(24.0), HANDLE.max(24.0))))
                .sense(Sense::DRAG)
                .priority(HitPriority::new(HitLevel::Handle, 0))
                .cursor(CursorIcon::ResizeNwSe)
                .pointer_only("Alt with the arrow keys resizes the focused field");
        }
    }

    fn update(&mut self, cx: &mut Cx<'_, Self>) {
        let rect = cx.rect;
        let frame = self.frame;
        let mut change: Option<(usize, FieldRect)> = None;
        let mut remove_at = None;
        let mut add_rect = None;
        for i in self.declared.clone().into_iter().filter(|i| *i < self.fields.len()) {
            // A press selects; a drag moves; the corner resizes.
            match cx.part(FIELD.at(i as u64)).press.phase {
                PressPhase::Down { .. } => self.placement.selected = Some(i),
                PressPhase::Drag { delta, .. } if !self.turned => {
                    let view = self.view(rect.min);
                    let [l, t, r, b] = view.protocol_to_screen(&self.fields[i].rect);
                    let (d, from) = (delta, self.fields[i].rect);
                    let moved = view.screen_to_protocol([l + f64::from(d.x), t + f64::from(d.y)], [r + f64::from(d.x), b + f64::from(d.y)]);
                    change = Some((i, FieldRect { width: from.width, height: from.height, ..frame.keep_inside(moved) }));
                }
                _ => {}
            }
            if let PressPhase::Drag { pos, .. } | PressPhase::DragStart { pos, .. } = cx.part(CORNER.at(i as u64)).press.phase {
                let view = self.view(rect.min);
                let [l, t, _, _] = view.protocol_to_screen(&self.fields[i].rect);
                let new = view.screen_to_protocol([l, t], [f64::from(pos.x), f64::from(pos.y)]);
                change = Some((i, settled(frame, new)));
                self.placement.selected = Some(i);
            }
        }
        // A rectangle drawn on the bare page (not declared on a page that takes no fields).
        let page_press = if self.turned { PressPhase::Idle } else { cx.part(PAGE).press.phase };
        match page_press {
            PressPhase::Down { start, .. } => {
                self.placement.drawing = Some(start.origin);
                self.placement.selected = None;
            }
            PressPhase::Release { pos, .. } => {
                if let Some(from) = self.placement.drawing.take() {
                    let view = self.view(rect.min);
                    let drawn = view.screen_to_protocol([f64::from(from.x), f64::from(from.y)], [f64::from(pos.x), f64::from(pos.y)]);
                    if drawn.width >= MIN_SIZE[0] && drawn.height >= MIN_SIZE[1] {
                        add_rect = Some(drawn);
                    }
                }
            }
            PressPhase::Drag { pos, .. } => self.placement.drawing_to = Some(pos),
            _ => {}
        }
        if !matches!(page_press, PressPhase::Drag { .. }) {
            self.placement.drawing_to = None;
        }
        // Keys, for the field that has the focus.
        let focused = cx.active_part().and_then(|p| self.declared.iter().copied().find(|i| *i < self.fields.len() && p == FIELD.at(*i as u64)));
        if let Some(i) = focused {
            self.placement.selected = Some(i);
        }
        while let Some((step, mods)) = cx.intents().take_move() {
            let Some(i) = focused.filter(|_| !self.turned) else { continue };
            let unit = if mods.extend { BIG_STEP } else { STEP };
            let (dx, dy) = match step {
                NavMove::Back => (-unit, 0.0),
                NavMove::Forward => (unit, 0.0),
                NavMove::Up => (0.0, unit),
                NavMove::Down => (0.0, -unit),
                _ => continue,
            };
            let now = change.filter(|(c, _)| *c == i).map_or(self.fields[i].rect, |(_, r)| r);
            // Up is up (the protocol's y grows upwards); Alt moves the bottom-right corner instead of the field.
            change = Some((i, if mods.fine { resize_by(frame, now, dx, dy) } else { nudge(frame, now, dx, dy) }));
        }
        if cx.intents().take(Intent::delete(false, Granularity::Unit)) {
            remove_at = focused.filter(|_| !self.turned);
        }
        if let Some((i, rect)) = change {
            self.fields[i].rect = rect;
        }
        if let Some(rect) = add_rect {
            add(self.placement, self.fields, self.names, frame, self.kind, rect);
        }
        if let Some(i) = remove_at {
            remove(self.placement, self.fields, self.names, i);
        }
    }

    fn access(&self, access: &mut Access, _: &Cx<'_, Self>) {
        for i in self.declared.iter().copied().filter(|i| *i < self.fields.len()) {
            let node = access.node(FIELD.at(i as u64), Role::BUTTON);
            node.name = Name::Text(field_label(self.names, self.fields, i));
        }
    }

    fn paint(&mut self, ui: &mut PaintUi<'_>, cx: &Cx<'_, Self>) {
        let (rect, style) = (cx.rect, cx.style);
        let draw = ui.draw();
        match self.texture {
            Some(texture) => draw.texture(rect, texture, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))),
            None => {
                draw.fill(&PaintShape::Rect(rect, CornerRadius::ZERO), style.paper);
                draw.text(rect, &TextRun::new(tl!("Drawing the page…").to_string()).color(style.waiting).align(HAlign::Center));
            }
        }
        draw.stroke(&PaintShape::Rect(rect, CornerRadius::ZERO), StrokeWidth::Thin, style.edge);
        let colour = |signer: usize| style.signers[signer % style.signers.len()];
        let outline = |draw: &craft::ui::primitives::Draw<'_>, r: Rect, signer: usize, width: StrokeWidth| match pattern(signer) {
            None => draw.stroke(&PaintShape::Rect(r, CornerRadius::ZERO), width, colour(signer)),
            Some(dashes) => {
                draw.dashed(&[r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()], dashes, width, colour(signer))
            }
        };
        let view = self.view(rect.min);
        for i in self.on_page() {
            let field = &self.fields[i];
            let [l, t, rr, b] = view.protocol_to_screen(&field.rect);
            let r = Rect::from_min_max(pos2(l as f32, t as f32), pos2(rr as f32, b as f32));
            let selected = self.placement.selected == Some(i);
            draw.faded(if selected { 0.28 } else { 0.16 }, |d| d.fill(&PaintShape::Rect(r, CornerRadius::ZERO), colour(field.signer)));
            outline(&draw, r, field.signer, if selected { StrokeWidth::Thick } else { StrokeWidth::Medium });
            // The signer's number and name, on a plate, so the owner is told in text and not only by colour or pattern.
            let run = TextRun::new(format!("{} {}", field.signer + 1, signer_name(self.names, field.signer)))
                .role(TypeRole::Caption)
                .color(style.chip_text);
            let layout = draw.layout(&run, f32::INFINITY);
            let size = layout.galley.size() + vec2(8.0, 4.0);
            let chip = Rect::from_min_size(r.min, size).intersect(r);
            if chip.is_positive() {
                draw.fill(&PaintShape::Rect(chip, CornerRadius::ZERO), style.chip);
                draw.clipped(chip, |inside| inside.galley(r.min + vec2(4.0, 2.0), &layout));
            }
            if selected {
                let handle = Rect::from_center_size(r.right_bottom(), vec2(HANDLE, HANDLE));
                draw.fill(&PaintShape::Rect(handle, CornerRadius::ZERO), style.chip);
                draw.stroke(&PaintShape::Rect(handle, CornerRadius::ZERO), StrokeWidth::Medium, colour(field.signer));
            }
        }
        if let (Some(from), Some(to)) = (self.placement.drawing, self.placement.drawing_to) {
            let band = Rect::from_two_pos(from, to).intersect(rect);
            draw.faded(0.15, |d| d.fill(&PaintShape::Rect(band, CornerRadius::ZERO), colour(self.placement.signer)));
            outline(&draw, band, self.placement.signer, StrokeWidth::Medium);
        }
    }

    fn finish(self, cx: Cx<'_, Self>) -> egui::Response {
        cx.response.clone()
    }
}

#[allow(clippy::too_many_arguments)]
fn page_canvas(
    ui: &mut Ui,
    placement: &mut Placement,
    fields: &mut Vec<Field>,
    names: &[String],
    document: &DocumentToSend,
    frame: &PageFrame,
    kind: &str,
    turned: bool,
    zoom: f32,
    size: egui::Vec2,
    ppp: f32,
) {
    let (area, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let scale = (zoom * ppp).clamp(0.1, 8.0);
    let texture = placement.picture(ui.ctx(), document, scale).map(|t| t.id());
    // A field asked to take the focus (just added, or the one next to a removed one) gets it in this pass.
    let wanted = placement.focus.take();
    let canvas =
        FieldCanvas { common: Common::new(), placement, fields, names, frame, kind, texture, zoom: f64::from(zoom), turned, declared: Vec::new() }
            .label(tl!("Signature fields"));
    let response = canvas.show_at(ui, area);
    if let Some(i) = wanted {
        craft::ui::runtime::focus::request(ui.ctx(), FocusTarget::Part(response.id, FIELD.at(i as u64)));
    }
}

/// The warning before sending: which signers will sign without a visible signature. `None` when
/// the provider takes no fields (there is nothing to say) or every signer has one.
pub(crate) fn unplaced_notice(fields: &[Field], names: &[String]) -> Option<String> {
    let missing = without_field(fields, names.len());
    if missing.is_empty() {
        return None;
    }
    if missing.len() == names.len() {
        return Some(tl!("No signature fields are placed: every signer signs without a visible signature.").to_string());
    }
    let list = missing.iter().map(|s| signer_name(names, *s)).collect::<Vec<_>>().join(", ");
    Some(crate::i18n::fmt(tl!("No signature field is placed for {names}: they will sign without a visible signature."), &[("names", &list)]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfcraft_render::PageInfo;

    fn frame() -> PageFrame {
        PageFrame::from_info(1, &PageInfo { width: 200.0, height: 300.0, label: "1".into(), crop: [0.0, 0.0, 200.0, 300.0], rotation: 0 })
    }

    fn rect(x: f64, y: f64, w: f64, h: f64) -> FieldRect {
        FieldRect { x, y, width: w, height: h }
    }

    #[test]
    fn keys_move_a_field_the_way_they_point_and_never_off_the_page() {
        let f = frame();
        let start = rect(50.0, 100.0, 80.0, 30.0);
        let up = nudge(&f, start, 0.0, 10.0);
        let right = nudge(&f, start, 10.0, 0.0);
        assert!(up.y > start.y, "up moves up: the protocol's y grows upwards");
        assert!(right.x > start.x && right.y == start.y);
        let far = nudge(&f, start, 1000.0, 1000.0);
        assert!(f.contains(&far) && far.width == start.width && far.height == start.height, "{far:?}");
    }

    #[test]
    fn resizing_keeps_the_top_left_corner_and_stops_at_the_edge_and_at_the_smallest_size() {
        let f = frame();
        let start = rect(50.0, 100.0, 80.0, 30.0);
        let wider = resize_by(&f, start, 20.0, 0.0);
        assert!(wider.width > start.width && wider.x == start.x && wider.y == start.y);
        // The bottom-right corner moving down makes the field taller and the top edge stays.
        let taller = resize_by(&f, start, 0.0, -15.0);
        assert!(taller.height > start.height && (taller.y + taller.height - (start.y + start.height)).abs() < 1e-9);
        let tiny = resize_by(&f, start, -500.0, 500.0);
        assert!(tiny.width > 0.0 && tiny.height > 0.0 && tiny.width <= start.width, "{tiny:?}");
        let huge = resize_by(&f, start, 5000.0, -5000.0);
        assert!(f.contains(&huge), "{huge:?}");
    }

    #[test]
    fn a_field_added_without_dragging_is_centred_inside_the_page() {
        let f = frame();
        let r = default_rect(&f);
        assert!(f.contains(&r));
        assert!(((r.x + r.width / 2.0) - f.width / 2.0).abs() < 1e-9 && ((r.y + r.height / 2.0) - f.height / 2.0).abs() < 1e-9);
        let small = PageFrame::from_info(1, &PageInfo { width: 50.0, height: 20.0, label: "1".into(), crop: [0.0, 0.0, 50.0, 20.0], rotation: 0 });
        assert!(small.contains(&default_rect(&small)), "a page smaller than the default field still holds it");
    }

    #[test]
    fn removing_a_signer_takes_its_fields_and_keeps_the_others_with_their_people() {
        let field = |signer| Field::signature(signer, 1, rect(0.0, 0.0, 30.0, 12.0), 0);
        let mut fields = vec![field(0), field(1), field(2), field(1)];
        after_removing_signer(&mut fields, 1);
        assert_eq!(fields.iter().map(|f| f.signer).collect::<Vec<_>>(), vec![0, 1], "signer 2's fields are gone, signer 3 became signer 2");
    }

    #[test]
    fn every_signer_without_a_field_is_named_before_sending() {
        let names = vec!["Ada".to_owned(), "".to_owned(), "Cy".to_owned()];
        let fields = vec![Field::signature(1, 1, rect(0.0, 0.0, 30.0, 12.0), 0)];
        let notice = unplaced_notice(&fields, &names).unwrap();
        assert!(notice.contains("Ada") && notice.contains("Cy") && !notice.contains("Recipient 2"), "{notice}");
        assert!(unplaced_notice(&[Field::signature(0, 1, rect(0.0, 0.0, 30.0, 12.0), 0)], &["Ada".into()]).is_none());
        assert!(unplaced_notice(&[], &names).unwrap().contains("every signer"));
    }
}

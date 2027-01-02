//! 設定画面の窓（Mac）。[`Line`] を標準の部品に写し、押されたことを返すだけ。何を出すかは [`crate::settings`]。
//!
//! 窓は winit が作る（閉じる、キー、大きさは、winit のイベントで受ける）。同じ窓の `contentView` に部品を足す。
//! 部品に `target`／`action` は付けない（unsafe が要る）。押されたことは、部品の `state` と、
//! こちらが最後に入れた値の違いで知る（[`Window::presses`]）。

use crate::settings::{Key, Line, Row, SUB_HEIGHT, Style, WINDOW_TITLE};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBezelStyle, NSButton, NSButtonType, NSColor, NSFont, NSLineBreakMode, NSScrollView,
    NSSwitch, NSTextField, NSView, NSWindow,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::collections::{BTreeMap, BTreeSet};
use winit::dpi::LogicalSize;
use winit::event_loop::ActiveEventLoop;
use winit::window::Window as Frame;

const MARGIN: f64 = 20.0;
const INDENT: f64 = 18.0;
/// ▸ の幅と、名前との間
const DISCLOSURE: f64 = 20.0;
const SWITCH: NSSize = NSSize { width: 40.0, height: 22.0 };

/// 本人がしたこと
pub(crate) enum Press {
    /// スイッチを、この向きにした
    Switch(Key, bool),
    /// ▸ を、開く（true）か閉じる向きにした
    Expand(Key, bool),
}

/// 行の部品のうち、作り直さないもの。捨てると、窓から外れる
struct Controls {
    switch: Retained<NSSwitch>,
    /// 最後に入れた向き
    on: bool,
    disclosure: Option<(Retained<NSButton>, bool)>,
}

impl Drop for Controls {
    fn drop(&mut self) {
        self.switch.removeFromSuperview();
        if let Some((button, _)) = &self.disclosure {
            button.removeFromSuperview();
        }
    }
}

/// 開いている窓。捨てると、閉じて、部品も捨てる
pub(crate) struct Window {
    // 部品を先に捨ててから、窓を閉じる
    rows: BTreeMap<Key, Controls>,
    labels: Vec<Retained<NSTextField>>,
    document: Retained<NSView>,
    scroll: Retained<NSScrollView>,
    frame: Frame,
    /// いま写してあるものと、そのときの見える大きさ
    shown: Vec<Line>,
    size: NSSize,
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width.max(0.0), height))
}

/// winit が作った窓を、題で探す。閉じた直後の窓が残っていても、見えているほうを取る
fn find(mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
    let windows = NSApplication::sharedApplication(mtm).windows();
    (0..windows.count()).rev().map(|i| windows.objectAtIndex(i)).find(|w| w.isVisible() && w.title().to_string() == WINDOW_TITLE)
}

fn state(on: bool) -> isize {
    isize::from(on)
}

impl Window {
    /// 主スレッドで呼ぶ。前に出して返す。作れなければ None
    pub(crate) fn open(events: &ActiveEventLoop) -> Option<Window> {
        let mtm = MainThreadMarker::new()?;
        let attributes = Frame::default_attributes()
            .with_title(WINDOW_TITLE)
            .with_inner_size(LogicalSize::new(480.0, 560.0))
            .with_min_inner_size(LogicalSize::new(440.0, 300.0));
        let frame = events.create_window(attributes).ok()?;
        let content = find(mtm)?.contentView()?;
        let scroll = NSScrollView::new(mtm);
        scroll.setFrame(content.bounds());
        scroll.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        scroll.setHasVerticalScroller(true);
        scroll.setDrawsBackground(false);
        let document = NSView::new(mtm);
        scroll.setDocumentView(Some(&document));
        content.addSubview(&scroll);
        let window =
            Window { rows: BTreeMap::new(), labels: Vec::new(), document, scroll, frame, shown: Vec::new(), size: NSSize::new(0.0, 0.0) };
        window.front();
        Some(window)
    }

    /// 前に出して、キー操作が効くようにする。Dock には出さないまま
    pub(crate) fn front(&self) {
        self.frame.set_minimized(false);
        self.frame.focus_window();
    }

    pub(crate) fn id(&self) -> winit::window::WindowId {
        self.frame.id()
    }

    /// 最後に写したあとで、本人が替えた部品
    pub(crate) fn presses(&self) -> Vec<Press> {
        let mut out = Vec::new();
        for (key, controls) in &self.rows {
            let on = controls.switch.state() != 0;
            if on != controls.on {
                out.push(Press::Switch(key.clone(), on));
            }
            if let Some((button, open)) = &controls.disclosure {
                let now = button.state() != 0;
                if now != *open {
                    out.push(Press::Expand(key.clone(), now));
                }
            }
        }
        out
    }

    /// `lines` を写す。並びと見える大きさが同じなら、部品の向きを合わせるだけ
    pub(crate) fn render(&mut self, lines: Vec<Line>) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let size = self.scroll.contentView().bounds().size;
        if size != self.size || lines != self.shown {
            self.layout(mtm, &lines, size);
            self.size = size;
        }
        // 受け付けなかった押し方は、並びが同じでも、部品の向きだけが違っている
        for line in &lines {
            let Line::Folder(row) = line else { continue };
            let Some(controls) = self.rows.get_mut(&row.key) else { continue };
            if controls.switch.state() != state(row.on) {
                controls.switch.setState(state(row.on));
            }
            controls.on = row.on;
            controls.switch.setEnabled(row.enabled);
            if let (Some((button, shown)), Some(open)) = (&mut controls.disclosure, row.open) {
                if button.state() != state(open) {
                    button.setState(state(open));
                }
                *shown = open;
            }
        }
        self.shown = lines;
    }

    fn layout(&mut self, mtm: MainThreadMarker, lines: &[Line], size: NSSize) {
        let clip = self.scroll.contentView();
        // 上からどれだけ動かしていたか。下が原点なので、高さが替わる前に覚える
        let seen = clip.bounds();
        let scrolled = match self.shown.is_empty() {
            true => 0.0,
            false => (self.document.frame().size.height - seen.origin.y - seen.size.height).max(0.0),
        };
        let total: f64 = lines.iter().map(|l| f64::from(l.height())).sum::<f64>() + MARGIN * 2.0;
        let height = total.max(size.height);
        self.document.setFrame(rect(0.0, 0.0, size.width, height));

        for label in self.labels.drain(..) {
            label.removeFromSuperview();
        }
        let visible: BTreeSet<&Key> = lines.iter().filter_map(|l| if let Line::Folder(r) = l { Some(&r.key) } else { None }).collect();
        self.rows.retain(|key, _| visible.contains(key));

        let mut top = MARGIN;
        for line in lines {
            let tall = f64::from(line.height());
            // 行の上からの位置を、下が原点の座標にする
            let at = |x: f64, down: f64, width: f64, h: f64| rect(x, height - top - down - h, width, h);
            match line {
                Line::Text { style, text } => {
                    let full = size.width - MARGIN * 2.0;
                    let string = NSString::from_str(text);
                    let label = match style {
                        Style::Description | Style::Message => NSTextField::wrappingLabelWithString(&string, mtm),
                        Style::Title | Style::Heading => NSTextField::labelWithString(&string, mtm),
                    };
                    let (down, h) = match style {
                        Style::Title => (0.0, 22.0),
                        Style::Description => (0.0, 36.0),
                        Style::Heading => (8.0, 18.0),
                        Style::Message => (2.0, 36.0),
                    };
                    match style {
                        Style::Title => label.setFont(Some(&NSFont::boldSystemFontOfSize(15.0))),
                        Style::Heading => label.setFont(Some(&NSFont::boldSystemFontOfSize(13.0))),
                        Style::Description => label.setFont(Some(&NSFont::systemFontOfSize(12.0))),
                        Style::Message => label.setTextColor(Some(&NSColor::secondaryLabelColor())),
                    }
                    label.setFrame(at(MARGIN, down, full, h));
                    self.document.addSubview(&label);
                    self.labels.push(label);
                }
                Line::Folder(row) => {
                    let left = MARGIN + INDENT * row.depth as f64;
                    let x = left + DISCLOSURE;
                    let right = size.width - MARGIN - SWITCH.width;
                    let width = right - x - 8.0;
                    let mut put = |text: &str, down: f64, h: f64, font: f64, color: Option<Retained<NSColor>>| {
                        let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
                        label.setFont(Some(&NSFont::systemFontOfSize(font)));
                        label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
                        if let Some(color) = color {
                            label.setTextColor(Some(&color));
                        }
                        label.setToolTip(Some(&NSString::from_str(text)));
                        label.setFrame(at(x, down, width, h));
                        self.document.addSubview(&label);
                        self.labels.push(label);
                    };
                    put(&row.name, 4.0, 18.0, 13.0, None);
                    put(&row.detail, 23.0, 16.0, 11.0, Some(NSColor::secondaryLabelColor()));
                    let mut down = 40.0;
                    if let Some(hint) = row.hint {
                        put(hint, down, 16.0, 11.0, Some(NSColor::secondaryLabelColor()));
                        down += f64::from(SUB_HEIGHT);
                    }
                    if let Some(error) = &row.error {
                        put(error, down, 16.0, 11.0, Some(NSColor::systemRedColor()));
                    }
                    let controls = self.controls(mtm, row);
                    controls.switch.setFrame(at(right, 10.0, SWITCH.width, SWITCH.height));
                    if let Some((button, _)) = &controls.disclosure {
                        button.setFrame(at(left, 5.0, 16.0, 16.0));
                    }
                }
            }
            top += tall;
        }

        let bottom = (height - size.height - scrolled).max(0.0);
        clip.scrollToPoint(NSPoint::new(0.0, bottom));
        self.scroll.reflectScrolledClipView(&clip);
    }

    /// その行のスイッチと ▸。なければ作る
    fn controls(&mut self, mtm: MainThreadMarker, row: &Row) -> &Controls {
        let document = &self.document;
        let controls = self.rows.entry(row.key.clone()).or_insert_with(|| {
            let switch = NSSwitch::initWithFrame(NSSwitch::alloc(mtm), rect(0.0, 0.0, SWITCH.width, SWITCH.height));
            switch.setState(state(row.on));
            document.addSubview(&switch);
            Controls { switch, on: row.on, disclosure: None }
        });
        // 中のフォルダは、あとから増えたり、なくなったりする
        if row.open.is_none() {
            if let Some((button, _)) = controls.disclosure.take() {
                button.removeFromSuperview();
            }
        } else if controls.disclosure.is_none() {
            let button = NSButton::new(mtm);
            button.setButtonType(NSButtonType::PushOnPushOff);
            button.setBezelStyle(NSBezelStyle::Disclosure);
            button.setTitle(&NSString::from_str(""));
            let open = row.open == Some(true);
            button.setState(state(open));
            document.addSubview(&button);
            controls.disclosure = Some((button, open));
        }
        controls
    }
}

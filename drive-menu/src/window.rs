//! 設定画面の窓（Mac）。[`Line`] を標準の部品に写し、押されたことを返すだけ。何を出すかは [`crate::settings`]。
//! 部品は、見えている所の近くの行の分だけ持つ（[`crate::scroll`]）。
//!
//! 窓は winit が作る（閉じる、キー、大きさは、winit のイベントで受ける）。同じ窓の `contentView` に部品を足す。
//! 部品に `target`／`action` は付けない（unsafe が要る）。押されたことは、部品の `state` と、
//! こちらが最後に入れた値の違いで知る（[`Window::presses`]）。

use crate::scroll::{Seen, near, offset, origin};
use crate::settings::{Key, Line, Press, Row, SUB_HEIGHT, Style, WINDOW_TITLE};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSAutoresizingMaskOptions, NSBezelStyle, NSButton, NSButtonType, NSColor, NSFont, NSLineBreakMode,
    NSScrollView, NSSwitch, NSTextField, NSView, NSWindow,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::collections::BTreeMap;
use winit::dpi::LogicalSize;
use winit::event_loop::ActiveEventLoop;
use winit::window::Window as Frame;

const MARGIN: f64 = 20.0;
const INDENT: f64 = 18.0;
/// ▸ の幅と、名前との間
const DISCLOSURE: f64 = 20.0;
const SWITCH: NSSize = NSSize { width: 40.0, height: 22.0 };

/// 行の部品のうち、文字が替わっても作り直さないもの。捨てると、窓から外れる
struct Controls {
    switch: Retained<NSSwitch>,
    /// 最後に入れた向き
    on: bool,
    /// 読み上げの名前にしたフォルダ名
    name: String,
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

/// 文字の部品と、行の中の位置
struct Label {
    view: Retained<NSTextField>,
    x: f64,
    /// 行の上端から
    down: f64,
    height: f64,
    /// 窓の右端との間
    right: f64,
}

impl Drop for Label {
    fn drop(&mut self) {
        self.view.removeFromSuperview();
    }
}

/// 部品を持っている行
struct Built {
    /// 文字の部品を作ったときの中身
    line: Line,
    labels: Vec<Label>,
    controls: Option<Controls>,
}

/// 行を見分けるもの。文字だけの行は、上から何番目か
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Slot {
    Text(usize),
    Row(Key),
}

/// 開いている窓。捨てると、閉じて、部品も捨てる
pub(crate) struct Window {
    // 部品を先に捨ててから、窓を閉じる
    built: BTreeMap<Slot, Built>,
    document: Retained<NSView>,
    scroll: Retained<NSScrollView>,
    frame: Frame,
    /// いま写してあるもの
    shown: Vec<Line>,
    seen: Seen,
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

/// 行の文字の部品を作って、`document` に足す
fn labels(mtm: MainThreadMarker, document: &NSView, line: &Line) -> Vec<Label> {
    let mut out = Vec::new();
    let mut add = |view: Retained<NSTextField>, x: f64, down: f64, height: f64, right: f64| {
        document.addSubview(&view);
        out.push(Label { view, x, down, height, right });
    };
    match line {
        Line::Text { style, text } => {
            let string = NSString::from_str(text);
            let label = match style {
                Style::Description | Style::Message => NSTextField::wrappingLabelWithString(&string, mtm),
                Style::Title | Style::Heading => NSTextField::labelWithString(&string, mtm),
            };
            let (down, height) = match style {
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
            add(label, MARGIN, down, height, MARGIN);
        }
        Line::Folder(row) => {
            let x = MARGIN + INDENT * row.depth as f64 + DISCLOSURE;
            let mut put = |text: &str, down: f64, height: f64, font: f64, color: Option<Retained<NSColor>>| {
                let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
                label.setFont(Some(&NSFont::systemFontOfSize(font)));
                label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
                if let Some(color) = color {
                    label.setTextColor(Some(&color));
                }
                label.setToolTip(Some(&NSString::from_str(text)));
                add(label, x, down, height, MARGIN + SWITCH.width + 8.0);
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
        }
    }
    out
}

/// スイッチと ▸ を、`row` に合わせる。なければ作る
fn controls(mtm: MainThreadMarker, document: &NSView, found: &mut Option<Controls>, row: &Row) {
    let controls = found.get_or_insert_with(|| {
        let switch = NSSwitch::initWithFrame(NSSwitch::alloc(mtm), rect(0.0, 0.0, SWITCH.width, SWITCH.height));
        switch.setState(state(row.on));
        document.addSubview(&switch);
        Controls { switch, on: row.on, name: String::new(), disclosure: None }
    });
    // 受け付けなかった押し方は、中身が同じでも、部品の向きだけが違っている
    if controls.switch.state() != state(row.on) {
        controls.switch.setState(state(row.on));
    }
    controls.on = row.on;
    controls.switch.setEnabled(row.enabled);
    let renamed = controls.name != row.name;
    if renamed {
        controls.switch.setAccessibilityLabel(Some(&NSString::from_str(&row.name)));
        controls.name.clone_from(&row.name);
    }
    // 中のフォルダは、あとから増えたり、なくなったりする
    let Some(open) = row.open else {
        if let Some((button, _)) = controls.disclosure.take() {
            button.removeFromSuperview();
        }
        return;
    };
    let fresh = controls.disclosure.is_none();
    let (button, shown) = controls.disclosure.get_or_insert_with(|| {
        let button = NSButton::new(mtm);
        button.setButtonType(NSButtonType::PushOnPushOff);
        button.setBezelStyle(NSBezelStyle::Disclosure);
        button.setTitle(&NSString::from_str(""));
        button.setState(state(open));
        document.addSubview(&button);
        (button, open)
    });
    if button.state() != state(open) {
        button.setState(state(open));
    }
    if (fresh || renamed || *shown != open)
        && let Some(label) = row.disclosure_label()
    {
        button.setAccessibilityLabel(Some(&NSString::from_str(&label)));
    }
    *shown = open;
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
        let window = Window { built: BTreeMap::new(), document, scroll, frame, shown: Vec::new(), seen: Seen::default() };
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
        for (slot, built) in &self.built {
            let (Slot::Row(key), Some(controls)) = (slot, &built.controls) else { continue };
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

    /// 見える大きさが、最後に写したときと違う
    pub(crate) fn resized(&self) -> bool {
        let size = self.scroll.contentView().bounds().size;
        size.width != self.seen.width || size.height != self.seen.height
    }

    /// いまの位置を見る。大きさが替わっていれば、覚えている位置のまま
    fn look(&self) -> Seen {
        let seen = self.scroll.contentView().bounds();
        self.seen.next(self.document.frame().size.height, seen.origin.y, seen.size.width, seen.size.height)
    }

    /// 本人が送ったら、部品を持つ行を替える。中身の大きさと位置には触らない（慣性やはね返りを止めないため）。
    /// 大きさが替わったときは [`Window::render`] で。押されたものを取り込んでから呼ぶ
    pub(crate) fn follow(&mut self) {
        let seen = self.look();
        if !self.resized() && seen != self.seen {
            self.seen = seen;
            self.build();
        }
    }

    /// `lines` を写す。押されたものを取り込んでから呼ぶ
    pub(crate) fn render(&mut self, lines: Vec<Line>) {
        let resized = self.resized();
        let mut seen = self.look();
        self.shown = lines;
        let total: f64 = self.shown.iter().map(|l| f64::from(l.height())).sum::<f64>() + MARGIN * 2.0;
        let height = total.max(seen.height);
        // 大きさも高さも同じなら、位置を置き直さない（送っている途中の動きを止めないため）
        if resized || height != self.document.frame().size.height {
            self.document.setFrame(rect(0.0, 0.0, seen.width, height));
            let y = origin(height, seen.height, seen.top);
            let clip = self.scroll.contentView();
            clip.scrollToPoint(NSPoint::new(0.0, y));
            self.scroll.reflectScrolledClipView(&clip);
            seen.top = offset(height, y, seen.height);
        }
        self.seen = seen;
        self.build();
    }

    /// 見えている所の近くの行の部品を作り、置く。遠くなった行の部品は捨てる。中身が同じ行の部品は、作り直さない
    fn build(&mut self) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let document = &self.document;
        let size = document.frame().size;
        let heights = self.shown.iter().map(|l| f64::from(l.height()));
        let mut wanted = near(heights, MARGIN, self.seen.top, self.seen.height).into_iter().peekable();
        let mut old = std::mem::take(&mut self.built);
        let mut texts = 0;
        for (index, line) in self.shown.iter().enumerate() {
            if wanted.peek().is_none() {
                break;
            }
            if matches!(line, Line::Text { .. }) {
                texts += 1;
            }
            let Some((_, top)) = wanted.next_if(|&(i, _)| i == index) else { continue };
            let slot = match line {
                Line::Text { .. } => Slot::Text(texts),
                Line::Folder(row) => Slot::Row(row.key.clone()),
            };
            let mut built =
                old.remove(&slot).unwrap_or_else(|| Built { line: line.clone(), labels: labels(mtm, document, line), controls: None });
            if built.line != *line {
                built.labels = labels(mtm, document, line);
                built.line = line.clone();
            }
            // 行の上からの位置を、下が原点の座標にする
            let at = |x: f64, down: f64, width: f64, height: f64| rect(x, size.height - top - down - height, width, height);
            for label in &built.labels {
                label.view.setFrame(at(label.x, label.down, size.width - label.right - label.x, label.height));
            }
            if let Line::Folder(row) = line {
                controls(mtm, document, &mut built.controls, row);
                if let Some(controls) = &built.controls {
                    controls.switch.setFrame(at(size.width - MARGIN - SWITCH.width, 10.0, SWITCH.width, SWITCH.height));
                    if let Some((button, _)) = &controls.disclosure {
                        button.setFrame(at(MARGIN + INDENT * row.depth as f64, 5.0, 16.0, 16.0));
                    }
                }
            }
            self.built.insert(slot, built);
        }
    }
}

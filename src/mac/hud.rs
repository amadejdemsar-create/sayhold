//! A small pill that shows when the microphone is live. It ignores clicks and never takes focus.
//! The window server animates its layers, so the app itself has almost nothing to do while you speak.

use std::cell::RefCell;

use objc2::{MainThreadOnly, rc::Retained};
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing, NSBackingStoreType, NSColor, NSEvent, NSFont, NSFontAttributeName, NSFontWeightMedium,
    NSFontWeightSemibold, NSForegroundColorAttributeName, NSImage, NSImageSymbolConfiguration, NSPanel, NSScreen,
    NSStatusWindowLevel, NSView, NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask, NSWorkspace,
};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGPath;
use objc2_foundation::{NSAttributedString, NSDictionary, NSNumber, NSString, ns_string};
use objc2_quartz_core::{
    CABasicAnimation, CALayer, CAMediaTiming, CAMediaTimingFunction, CAMediaTimingFunctionName, CATextLayer, CATransaction,
    CATransform3D, kCAMediaTimingFunctionEaseIn, kCAMediaTimingFunctionEaseInEaseOut, kCAMediaTimingFunctionEaseOut,
};

use super::main_thread;
use crate::{
    hud::{BARS, Levels, Phase},
    settings::log,
    system::after,
};

const SIZE: CGSize = CGSize { width: 420.0, height: 64.0 };
const PILL: CGFloat = 36.0;
const EDGE: CGFloat = 15.0;
const GAP: CGFloat = 9.0;
const ICON: CGFloat = 14.0;

#[derive(Default)]
pub struct Pill(RefCell<Option<Drawn>>);

struct Drawn {
    panel: Retained<NSPanel>,
    stage: Retained<CALayer>,
    pill: Retained<CALayer>,
    content: Retained<CALayer>,
    bars: Vec<Retained<CALayer>>,
    scale: CGFloat,
    still: bool, // The system setting for less movement.
}

impl Pill {
    pub fn prepare(&self) {
        let mut drawn = Drawn::new(place().1);
        drawn.fill(&Phase::Listening);
        *self.0.borrow_mut() = Some(drawn);
    }

    pub fn appear(&self, phase: &Phase) {
        let mut slot = self.0.borrow_mut();
        let (at, scale) = place();
        // A new panel each time, made in 2 ms. macOS can drop an old one from all spaces but one, and then it never shows
        // over a full screen app again, whatever is set on it.
        let drawn = slot.insert(Drawn::new(scale));
        drawn.still = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        instantly(|| {
            drawn.present(false);
            drawn.fill(phase);
        });
        if let Some(at) = at {
            drawn.panel.setFrameOrigin(at);
        }
        drawn.panel.orderFrontRegardless();
        if !drawn.panel.isOnActiveSpace() {
            log("The pill is not on the space in front");
        }
        CATransaction::flush();
        animate(0.12, unsafe { kCAMediaTimingFunctionEaseOut }, || drawn.present(true));
        CATransaction::flush(); // On screen now, also when the microphone keeps the main thread busy next.
    }

    pub fn change(&self, phase: &Phase) {
        let mut slot = self.0.borrow_mut();
        let Some(drawn) = slot.as_mut() else { return };
        let mut old = None;
        animate(0.15, unsafe { kCAMediaTimingFunctionEaseOut }, || {
            let before = drawn.fill(phase);
            before.setOpacity(0.0);
            old = Some(before);
        });
        after(0.15, move || instantly(|| old.iter().for_each(|layer| layer.removeFromSuperlayer())));
        CATransaction::flush();
    }

    pub fn leave(&self) {
        if let Some(drawn) = self.0.borrow().as_ref() {
            animate(0.12, unsafe { kCAMediaTimingFunctionEaseIn }, || drawn.present(false));
        }
    }

    /// Nothing keeps animating behind a hidden window.
    pub fn gone(&self) {
        self.0.take();
    }

    pub fn level(&self, levels: &Levels) {
        if let Some(drawn) = self.0.borrow().as_ref() {
            animate(0.08, unsafe { kCAMediaTimingFunctionEaseOut }, || drawn.level(levels));
        }
    }
}

/// Bottom middle of the screen with the pointer, and how sharp that screen is.
fn place() -> (Option<CGPoint>, CGFloat) {
    let (mouse, mtm) = (NSEvent::mouseLocation(), main_thread());
    let inside = |r: CGRect| {
        (r.origin.x..r.origin.x + r.size.width).contains(&mouse.x) && (r.origin.y..r.origin.y + r.size.height).contains(&mouse.y)
    };
    let screen = NSScreen::screens(mtm).iter().find(|s| inside(s.frame())).or_else(|| NSScreen::mainScreen(mtm));
    let Some(screen) = screen else { return (None, 2.0) };
    let area = screen.visibleFrame();
    let x = area.origin.x + (area.size.width - SIZE.width) / 2.0;
    (Some(CGPoint { x, y: area.origin.y + 8.0 }), screen.backingScaleFactor())
}

fn animate(seconds: f64, curve: &CAMediaTimingFunctionName, change: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setAnimationDuration(seconds);
    CATransaction::setAnimationTimingFunction(Some(&CAMediaTimingFunction::functionWithName(curve)));
    change();
    CATransaction::commit();
}

fn instantly(change: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    change();
    CATransaction::commit();
}

fn rect(x: CGFloat, y: CGFloat, width: CGFloat, height: CGFloat) -> CGRect {
    CGRect { origin: CGPoint { x, y }, size: CGSize { width, height } }
}

fn white(alpha: CGFloat) -> Retained<NSColor> {
    NSColor::colorWithWhite_alpha(1.0, alpha)
}

/// macOS itself holds on to a panel until it is ordered out.
impl Drop for Drawn {
    fn drop(&mut self) {
        self.panel.orderOut(None);
    }
}

impl Drawn {
    fn new(scale: CGFloat) -> Self {
        let mtm = main_thread();
        let area = rect(0.0, 0.0, SIZE.width, SIZE.height);
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            area,
            style,
            NSBackingStoreType::Buffered,
            false,
        );
        // SAFETY: Rust owns the panel, so closing must not release it a second time.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setLevel(NSStatusWindowLevel);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(false);
        panel.setIgnoresMouseEvents(true);
        panel.setHidesOnDeactivate(false);
        // Without this macOS adds an animation of its own: the pill came, was gone after 0.06 s, and came back.
        panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
        let view = NSView::initWithFrame(NSView::alloc(mtm), area);
        view.setWantsLayer(true);
        panel.setContentView(Some(&view));

        let stage = CALayer::layer();
        stage.setFrame(area);
        let pill = CALayer::layer();
        pill.setCornerRadius(PILL / 2.0);
        pill.setBackgroundColor(Some(&NSColor::colorWithWhite_alpha(0.09, 1.0).CGColor()));
        pill.setBorderColor(Some(&white(0.18).CGColor()));
        pill.setBorderWidth(1.0);
        pill.setShadowColor(Some(&NSColor::blackColor().CGColor()));
        pill.setShadowOpacity(0.3);
        pill.setShadowRadius(8.0);
        pill.setShadowOffset(CGSize { width: 0.0, height: -3.0 });
        stage.addSublayer(&pill);
        if let Some(root) = view.layer() {
            root.addSublayer(&stage);
        }
        Self { panel, stage, pill, content: CALayer::layer(), bars: Vec::new(), scale, still: false }
    }

    fn present(&self, visible: bool) {
        let low = if visible || self.still { 0.0 } else { -8.0 };
        self.stage.setOpacity(if visible { 1.0 } else { 0.0 });
        self.stage.setTransform(CATransform3D::new_translation(0.0, low, 0.0));
    }

    /// Draws a phase, fits the pill around it, and returns what was drawn before.
    fn fill(&mut self, phase: &Phase) -> Retained<CALayer> {
        let content = CALayer::layer();
        self.bars.clear();
        let middle = PILL / 2.0;
        let green = NSColor::colorWithSRGBRed_green_blue_alpha(0.35, 0.85, 0.45, 1.0);
        let yellow = NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.78, 0.25, 1.0);
        let icon = match phase {
            Phase::Listening => {
                let dot = CALayer::layer();
                dot.setFrame(rect((ICON - 9.0) / 2.0, middle - 4.5, 9.0, 9.0));
                dot.setCornerRadius(4.5);
                let red = NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.27, 0.23, 1.0);
                dot.setBackgroundColor(Some(&red.CGColor()));
                dot
            }
            Phase::Notice(_, true) => self.symbol("checkmark", &green),
            Phase::Notice(_, false) => self.symbol("exclamationmark.triangle.fill", &yellow),
            _ => self.symbol("mic.fill", &white(0.7)),
        };
        content.addSublayer(&icon);
        let mut x = ICON + GAP;
        let words = self.words(phase.words());
        let size = words.bounds().size;
        words.setFrame(rect(x, (PILL - size.height) / 2.0, size.width, size.height));
        content.addSublayer(&words);
        x += size.width;
        match phase {
            Phase::Listening => {
                x += GAP;
                for i in 0..BARS {
                    let bar = CALayer::layer();
                    bar.setFrame(rect(x + 6.0 * i as CGFloat, middle - 10.0, 3.0, 20.0));
                    bar.setCornerRadius(1.5);
                    bar.setBackgroundColor(Some(&white(1.0).CGColor()));
                    content.addSublayer(&bar);
                    self.bars.push(bar);
                }
                x += 6.0 * BARS as CGFloat - 3.0;
                self.level(&[0.0; BARS]);
            }
            Phase::Working => {
                x += GAP;
                for i in 0..3 {
                    let dot = CALayer::layer();
                    dot.setFrame(rect(x + 8.0 * f64::from(i), middle - 2.0, 4.0, 4.0));
                    dot.setCornerRadius(2.0);
                    dot.setBackgroundColor(Some(&white(1.0).CGColor()));
                    dot.setOpacity(0.8);
                    if !self.still {
                        dot.addAnimation_forKey(&wave(0.215 * f64::from(i)), Some(ns_string!("wave")));
                    }
                    content.addSublayer(&dot);
                }
                x += 20.0;
            }
            _ => {}
        }
        let width = (x + 2.0 * EDGE).ceil();
        let left = ((SIZE.width - width) / 2.0).floor();
        let low = (SIZE.height - PILL) / 2.0;
        self.pill.setFrame(rect(left, low, width, PILL));
        // SAFETY: a null transform means none.
        let edge = unsafe { CGPath::with_rounded_rect(rect(0.0, 0.0, width, PILL), PILL / 2.0, PILL / 2.0, std::ptr::null()) };
        self.pill.setShadowPath(Some(&edge));
        instantly(|| {
            content.setFrame(rect(left + EDGE, low, x, PILL));
            content.setOpacity(1.0);
        });
        self.stage.addSublayer(&content);
        std::mem::replace(&mut self.content, content)
    }

    fn level(&self, levels: &Levels) {
        for (bar, level) in self.bars.iter().zip(levels) {
            if self.still {
                bar.setOpacity(0.2 + 0.8 * level);
            } else {
                bar.setTransform(CATransform3D::new_scale(1.0, 0.15 + 0.85 * f64::from(*level), 1.0));
            }
        }
    }

    fn words(&self, text: &str) -> Retained<CATextLayer> {
        // SAFETY: both attributes get the kind of object they are documented to take, and so does the text layer.
        unsafe {
            // A layer draws light text on dark a little thinner than a view does, so this is one weight up.
            let font = NSFont::systemFontOfSize_weight(13.0, NSFontWeightSemibold);
            let attributes = NSDictionary::from_slices(
                &[NSFontAttributeName, NSForegroundColorAttributeName],
                &[font.as_ref() as &objc2::runtime::AnyObject, white(1.0).as_ref()],
            );
            let string = NSString::from_str(text);
            let styled = NSAttributedString::initWithString_attributes(objc2::AnyThread::alloc(), &string, Some(&attributes));
            let layer = CATextLayer::layer();
            layer.setContentsScale(self.scale);
            let size = styled.size();
            layer.setBounds(rect(0.0, 0.0, size.width.ceil(), size.height.ceil()));
            layer.setString(Some(&styled));
            layer
        }
    }

    fn symbol(&self, name: &str, color: &NSColor) -> Retained<CALayer> {
        let layer = CALayer::layer();
        let shape = unsafe { NSImageSymbolConfiguration::configurationWithPointSize_weight(13.0, NSFontWeightMedium) };
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)
            .and_then(|image| image.imageWithSymbolConfiguration(&shape));
        if let Some(image) = image {
            let size = image.size();
            let mask = CALayer::layer();
            mask.setFrame(rect(0.0, 0.0, size.width, size.height));
            mask.setContentsScale(self.scale);
            layer.setFrame(rect((ICON - size.width) / 2.0, (PILL - size.height) / 2.0, size.width, size.height));
            layer.setBackgroundColor(Some(&color.CGColor()));
            // SAFETY: the image itself makes the contents, and the mask belongs to no other layer.
            unsafe {
                mask.setContents(Some(&image.layerContentsForContentsScale(self.scale)));
                layer.setMask(Some(&mask));
            }
        }
        layer
    }
}

/// A slow pulse that the window server repeats by itself.
fn wave(late: f64) -> Retained<CABasicAnimation> {
    let wave = CABasicAnimation::animationWithKeyPath(Some(ns_string!("opacity")));
    // SAFETY: opacity takes numbers.
    unsafe {
        wave.setFromValue(Some(&NSNumber::new_f64(0.2)));
        wave.setToValue(Some(&NSNumber::new_f64(1.0)));
        wave.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(kCAMediaTimingFunctionEaseInEaseOut)));
    }
    wave.setDuration(0.75);
    wave.setAutoreverses(true);
    wave.setRepeatCount(f32::INFINITY);
    wave.setTimeOffset(1.5 - late);
    wave
}

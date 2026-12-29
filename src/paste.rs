//! Puts a finished dictation where you started to speak, and says "Pasted" only when an app really took the text.
//! Without that, a window that jumps in front during a long dictation gets the text, and nobody notices.

use crate::{
    app::{App, app},
    system::{self, Offer, PASTE, Window, after, may_paste},
};

impl App {
    /// A window change right after a click or a key is your own. Any other, like a page opened by an agent, is not.
    pub fn window_changed(&self) {
        self.by_hand.set(system::touched());
    }

    /// The text belongs where the dictation started. Another window gets it only if you went there yourself and it can
    /// take it.
    fn destination(&self, origin: Option<Window>) -> Option<Window> {
        let front = Window::front();
        let Some(origin) = origin else { return front };
        if origin.is_front() || self.by_hand.get() && front.as_ref().is_some_and(Window::takes_text) {
            return front;
        }
        (!origin.gone()).then_some(origin)
    }

    /// Brings the window back if needed and waits until it has the keyboard.
    pub fn bring(&self, window: Option<Window>, done: impl FnOnce(bool) + 'static) {
        let Some(window) = window else { return done(false) };
        let away = !window.is_front();
        if away {
            window.raise();
        }
        look(window, 30, away, Box::new(done));
    }

    pub fn insert(&self, text: &str, origin: Option<Window>) {
        if text.is_empty() {
            return self.hud.notice("Nothing heard", false);
        }
        *self.last_dictation.borrow_mut() = text.into();
        #[cfg(feature = "checks")]
        if let Some(output) = self.output.borrow().as_ref() {
            return output(text, true);
        }
        if !may_paste(true) {
            *self.failure.borrow_mut() = Some(system::ALLOW_PASTE.into());
            return self.keep(text, system::ALLOW_PASTE);
        }
        let text = text.to_owned();
        self.bring(self.destination(origin), move |ready| {
            let Some(app) = app() else { return };
            if !ready {
                return app.keep(&text, &format!("Copied. Paste with {PASTE}"));
            }
            match Offer::new(&text) {
                Some(offer) => {
                    system::press_paste();
                    follow(text, offer, 60);
                }
                None => app.keep(&text, &format!("Copied. Paste with {PASTE}")),
            }
        });
    }

    /// Leaves the text on the clipboard, so pasting by hand always works after a failed paste.
    fn keep(&self, text: &str, message: &str) {
        system::copy(text);
        self.hud.notice(message, false);
        self.update();
    }
}

fn look(window: Window, left: u32, away: bool, done: Box<dyn FnOnce(bool)>) {
    if !window.is_front() && left > 0 {
        return after(0.05, move || look(window, left - 1, away, done));
    }
    // Time for the window to focus its field again, and for the shortcut's own keys to go up.
    after(if away { 0.35 } else { 0.15 }, move || done(window.is_front()));
}

/// Watches for three seconds whether some app reads the clipboard.
fn follow(text: String, offer: Offer, left: u32) {
    after(0.05, move || {
        let Some(app) = app() else { return };
        if offer.taken() {
            app.hud.notice("Pasted", true);
            app.update();
            after(0.8, move || offer.restore());
        } else if offer.outdated() {
            // Something new was copied meanwhile. That stays.
        } else if left > 0 {
            follow(text, offer, left - 1);
        } else {
            app.keep(&text, &format!("Not pasted. Click the field, then {PASTE}"));
        }
    });
}

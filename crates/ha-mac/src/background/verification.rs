//! Only the observation can be retried. A successful AXPress says that an
//! app accepted the request, not that it sent, saved, or otherwise committed.
use super::*;

impl<D: Desktop> Controller<D> {
    pub(super) fn menu_mark_changed(
        &self,
        window: &D::Node,
        node: &D::Node,
        prefix: &[String],
        original: &Control,
        stopped: &dyn Fn() -> bool,
    ) -> Option<bool> {
        let Kind::Menu {
            command: Some(before),
        } = &original.kind
        else {
            return None;
        };
        let (items, truncated) = self.desktop.menu_items(window, prefix, stopped).ok()?;
        if truncated {
            return None;
        }
        let mut matches = items.into_iter().filter(|(_, c)| c.label == original.label);
        let (current, info) = matches.next()?;
        if &current != node || matches.next().is_some() || info.role != original.role {
            return None;
        }
        let Kind::Menu {
            command: Some(mut after),
        } = info.kind
        else {
            return None;
        };
        let changed =
            before.mark.as_deref().unwrap_or_default() != after.mark.as_deref().unwrap_or_default();
        after.mark.clone_from(&before.mark);
        (before == &after).then_some(changed)
    }

    pub(super) fn press_once(
        &self,
        s: &Inspection<D::Node>,
        focus: D::Focus,
        stopped: &dyn Fn() -> bool,
        window_event: bool,
        dispatch: impl FnOnce() -> Result<(), String>,
        observe: impl Fn() -> Option<bool>,
    ) -> Result<bool, String> {
        let current = || {
            !stopped()
                && self.desktop.window(&s.bundle_id, &s.title).as_ref() == Ok(&s.window)
                && self.desktop.foreground_excluding(&s.window).as_ref() == Ok(&focus)
                && !stopped()
        };
        if !current() || s.created.elapsed() >= LIFETIME {
            return Err(STALE.into());
        }
        dispatch().map_err(|_| UNVERIFIED)?;
        let start = Instant::now();
        // Web views can handle a click asynchronously. A window event has
        // a required status label, so allow extra time for read-only proof.
        let delays: &[u64] = if window_event {
            &[0, 100, 250, 500, 750, 1100, 1500, 2000]
        } else {
            &[0, 40, 100, 200, 320, 500, 750]
        };
        let deadline = Duration::from_millis(*delays.last().unwrap_or(&0));
        for &delay in delays {
            let due = Duration::from_millis(delay);
            while let Some(remaining) = due.checked_sub(start.elapsed()) {
                if stopped() {
                    return Err(UNVERIFIED.into());
                }
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            if !current() {
                return Err(UNVERIFIED.into());
            }
            let observed = observe();
            // Even without a verifiable state, give the app time to process
            // the event before declaring that foreground focus was preserved.
            if observed == Some(true)
                || (!window_event && observed.is_none() && delay >= 100)
                || start.elapsed() >= deadline
            {
                if !current() {
                    return Err(UNVERIFIED.into());
                }
                return Ok(observed == Some(true));
            }
        }
        Ok(false)
    }
}

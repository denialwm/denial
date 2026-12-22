//! Runtime display policy layered over the saved output preferences.
//!
//! `outputs.conf` records which outputs the user wants lit. This policy
//! decides which connected outputs are lit right now. A closed lid covers the
//! built-in panels. So does a monitor that has shown a frame, when the user
//! keeps the phone's screen off beside a monitor
//! (`power.phoneScreenWithMonitor`). Unplugging every preferred output must
//! not leave the desktop dark while another connected output could show it.
//! These decisions are never saved: once a preferred output returns, the lid
//! opens or the monitor leaves, the saved preferences apply again unchanged.

use std::collections::{BTreeMap, BTreeSet};

use tracing::{info, warn};

/// Built-in panels share the lid with the keyboard deck.
pub(super) fn is_internal_panel(name: &str) -> bool {
    name.starts_with("DSI-") || name.starts_with("eDP-") || name.starts_with("LVDS-")
}

/// What can turn the built-in panels off right now. Like the lid it follows,
/// it is never saved, and an output-confirmation rollback keeps it.
#[derive(Clone, Debug, Default)]
pub(super) struct PanelCover {
    pub(super) lid_closed: bool,
    /// `power.phoneScreenWithMonitor` is off: a monitor that has shown a
    /// frame covers the panels.
    pub(super) monitor_covers: bool,
    pub(super) monitors: MonitorChecks,
}

impl PanelCover {
    /// What covers the panels while the `lit` outputs stay lit, if anything.
    /// The lid comes first. A monitor covers them only while it is among
    /// the lit outputs and shows its frames.
    fn reason(&self, lit: &[&str]) -> Option<CoverReason> {
        if self.lid_closed {
            Some(CoverReason::Lid)
        } else if self.monitor_covers && lit.iter().any(|name| self.monitors.shown(name)) {
            Some(CoverReason::Monitor)
        } else {
            None
        }
    }

    /// Whether the built-in panel `name`, dark now (`lit` false), waits for
    /// the DPMS debounce before it lights. While a monitor may cover the
    /// panels, a dark panel lights only because the monitor's connector went
    /// away, and a monitor asleep can drop its connector for a while.
    pub(super) fn panel_waits_for_debounce(&self, name: &str, lit: bool) -> bool {
        self.monitor_covers && is_internal_panel(name) && !lit
    }
}

/// Why the built-in panels are off.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CoverReason {
    /// The lid is closed.
    Lid,
    /// The user keeps the phone's screen off beside a monitor that shows
    /// its frames.
    Monitor,
}

/// How a page flip on a monitor went.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MonitorFlip {
    /// The flip carries a physical scanout time: the frame reached the
    /// monitor.
    Timed,
    /// The flip completed without a scanout time, as every flip does on a
    /// DisplayPort link that did not train.
    Untimed,
    /// Presentation on the monitor stopped.
    Stalled,
}

/// Untimed page flips in a row after which a monitor counts as failed. A
/// wake or a new mode can leave one such flip on a working link.
const UNTIMED_FLIPS_BEFORE_FAILURE: u8 = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MonitorState {
    /// No frame has reached the monitor yet.
    Waiting { untimed: u8 },
    /// A frame has reached it.
    Shown { untimed: u8 },
    /// Its frames never reached it or stopped. Only a reconnection starts it
    /// again, so a flaky link does not turn the panel off and on.
    Failed,
}

/// A change in what a monitor shows, for the journal and a topology rescan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MonitorChange {
    Shown,
    Failed,
}

/// What each connected monitor has shown since it connected.
///
/// Only a monitor that shows its frames covers the panels. The kernel
/// accepts commits to a link that failed to train and completes their flips,
/// so a monitor plugged in counts only once a flip on it carries a scanout
/// time. Until then the panels stay lit, and they light again when its
/// frames stop.
#[derive(Clone, Debug, Default)]
pub(super) struct MonitorChecks {
    monitors: BTreeMap<String, MonitorState>,
}

impl MonitorChecks {
    pub(super) fn shown(&self, name: &str) -> bool {
        matches!(self.monitors.get(name), Some(MonitorState::Shown { .. }))
    }

    /// Records a page flip on the output `name`, and returns the change it
    /// made. Built-in panels are not monitors and are not followed.
    pub(super) fn record(&mut self, name: &str, flip: MonitorFlip) -> Option<MonitorChange> {
        if is_internal_panel(name) {
            return None;
        }
        let previous = self
            .monitors
            .get(name)
            .copied()
            .unwrap_or(MonitorState::Waiting { untimed: 0 });
        let next = match (previous, flip) {
            (MonitorState::Failed, _) | (_, MonitorFlip::Stalled) => MonitorState::Failed,
            (_, MonitorFlip::Timed) => MonitorState::Shown { untimed: 0 },
            (
                MonitorState::Waiting { untimed } | MonitorState::Shown { untimed },
                MonitorFlip::Untimed,
            ) if untimed + 1 >= UNTIMED_FLIPS_BEFORE_FAILURE => MonitorState::Failed,
            (MonitorState::Waiting { untimed }, MonitorFlip::Untimed) => MonitorState::Waiting {
                untimed: untimed + 1,
            },
            (MonitorState::Shown { untimed }, MonitorFlip::Untimed) => MonitorState::Shown {
                untimed: untimed + 1,
            },
        };
        if next == previous {
            return None;
        }
        self.monitors.insert(name.to_owned(), next);
        match (previous, next) {
            (MonitorState::Waiting { .. }, MonitorState::Shown { .. }) => {
                Some(MonitorChange::Shown)
            }
            (_, MonitorState::Failed) => Some(MonitorChange::Failed),
            _ => None,
        }
    }

    /// Forgets the monitors no longer connected, so one plugged in again
    /// waits for its first frame.
    pub(super) fn retain_connected(&mut self, connected: impl Fn(&str) -> bool) {
        self.monitors.retain(|name, _| connected(name));
    }
}

/// How the lit outputs relate to the saved preferences.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum OutputPolicy {
    /// The saved preferences decide every lit output.
    Preferred,
    /// The lid or a monitor covers these built-in panels while another
    /// preferred output stays lit.
    Clamshell {
        covered: Vec<String>,
        reason: CoverReason,
    },
    /// The saved preferences disable every connected output, so this one
    /// stays lit until a preferred output returns.
    Fallback { output: String },
    /// The saved preferences disable every connected output, and the closed
    /// lid covers each remaining candidate.
    Covered,
}

impl OutputPolicy {
    /// Whether this policy, rather than the connector and the saved
    /// preferences, decides if `output` is lit.
    pub(super) fn overrides(&self, output: &str) -> bool {
        match self {
            Self::Clamshell { covered, .. } => covered.iter().any(|name| name == output),
            Self::Fallback { output: fallback } => fallback == output,
            Self::Preferred | Self::Covered => false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct OutputSelection {
    pub(super) lit: BTreeSet<String>,
    /// Connected outputs left off, in connector order.
    pub(super) unlit: Vec<String>,
    pub(super) policy: OutputPolicy,
}

impl OutputSelection {
    /// The connected built-in panels left dark, whatever keeps them dark.
    pub(super) fn dark_panels(&self) -> Vec<String> {
        self.unlit
            .iter()
            .filter(|name| is_internal_panel(name))
            .cloned()
            .collect()
    }
}

/// Chooses which `connected` outputs are lit.
///
/// Preferred outputs are lit, except built-in panels that the closed lid or
/// a monitor covers while another preferred output stays lit. A monitor
/// covers them only while it is lit itself, so a monitor that `disabled=`
/// turns off covers nothing. When the preferences disable every connected
/// output, one output is lit anyway. A built-in panel the user can see comes
/// first, because a disabled external output may be a switched-off TV, a
/// projector, or a capture device. Any external output comes next. A panel
/// under a closed lid is never chosen; nothing is lit until the lid opens or
/// another output appears.
pub(super) fn select_outputs<'a>(
    connected: impl IntoIterator<Item = &'a str>,
    disabled: &BTreeSet<String>,
    cover: &PanelCover,
) -> OutputSelection {
    let connected = connected.into_iter().collect::<Vec<_>>();
    let preferred = connected
        .iter()
        .copied()
        .filter(|name| !disabled.contains(*name))
        .collect::<Vec<_>>();

    let (lit, policy) = if preferred.is_empty() {
        let visible_panel = connected
            .iter()
            .find(|name| is_internal_panel(name) && !cover.lid_closed);
        let external = connected.iter().find(|name| !is_internal_panel(name));
        match visible_panel.or(external) {
            Some(output) => (
                vec![*output],
                OutputPolicy::Fallback {
                    output: (*output).to_owned(),
                },
            ),
            None if connected.is_empty() => (Vec::new(), OutputPolicy::Preferred),
            None => (Vec::new(), OutputPolicy::Covered),
        }
    } else {
        let reason = cover.reason(&preferred);
        let covered = preferred
            .iter()
            .copied()
            .filter(|name| reason.is_some() && is_internal_panel(name))
            .collect::<Vec<_>>();
        match reason {
            Some(reason) if !covered.is_empty() && covered.len() < preferred.len() => {
                let lit = preferred
                    .into_iter()
                    .filter(|name| !covered.contains(name))
                    .collect();
                let covered = covered.into_iter().map(str::to_owned).collect();
                (lit, OutputPolicy::Clamshell { covered, reason })
            }
            _ => (preferred, OutputPolicy::Preferred),
        }
    };

    let lit = lit.into_iter().map(str::to_owned).collect::<BTreeSet<_>>();
    let unlit = connected
        .into_iter()
        .filter(|name| !lit.contains(*name))
        .map(str::to_owned)
        .collect();
    OutputSelection { lit, unlit, policy }
}

/// Updates the saved preferences so that they light the `requested` outputs.
///
/// Settings submits the outputs it shows as lit. That list includes a
/// fallback output and leaves out covered panels, so copying it would save
/// those transient states as preferences. A preference changes only where
/// the current preferences would not light the submitted layout. The
/// comparison repeats because one change can end a fallback or a clamshell.
/// A covered panel stays unlit whatever its preference.
pub(super) fn reconcile_disabled_outputs(
    connected: &[&str],
    disabled: &BTreeSet<String>,
    cover: &PanelCover,
    requested: impl Fn(&str) -> bool,
) -> BTreeSet<String> {
    let mut disabled = disabled.clone();
    // Each pass only moves preferences to their requested value, so every
    // preference changes at most once and the loop ends.
    loop {
        let lit = select_outputs(connected.iter().copied(), &disabled, cover).lit;
        let mut changed = false;
        for &name in connected {
            let wanted = requested(name);
            if wanted == lit.contains(name) {
                continue;
            }
            changed |= if wanted {
                disabled.remove(name)
            } else {
                disabled.insert(name.to_owned())
            };
        }
        if !changed {
            return disabled;
        }
    }
}

/// Reports each change of the display policy once, instead of on every
/// connector rescan.
#[derive(Debug, Default)]
pub(super) struct OutputPolicyJournal {
    reported: Option<OutputSelection>,
}

impl OutputPolicyJournal {
    pub(super) fn record(&mut self, selection: &OutputSelection) {
        let previous = self.reported.replace(selection.clone());
        let previous = previous.as_ref();
        if previous.is_some_and(|previous| {
            previous.policy == selection.policy && previous.unlit == selection.unlit
        }) {
            return;
        }
        match &selection.policy {
            OutputPolicy::Preferred => {
                if previous.is_some_and(|previous| previous.policy != OutputPolicy::Preferred) {
                    info!("the saved display preferences apply again");
                }
                if !selection.unlit.is_empty() {
                    info!(
                        off = ?selection.unlit,
                        "leaving connected displays off as the saved preferences ask"
                    );
                }
            }
            OutputPolicy::Clamshell {
                covered,
                reason: CoverReason::Lid,
            } => info!(
                ?covered,
                "the lid is closed; turning off the built-in panel while another display stays on"
            ),
            OutputPolicy::Clamshell {
                covered,
                reason: CoverReason::Monitor,
            } => info!(
                ?covered,
                "the phone screen stays off beside a monitor; turning off the built-in panel \
                 while the monitor shows the desktop"
            ),
            OutputPolicy::Fallback { output } => warn!(
                output,
                "the saved preferences turn off every connected display; \
                 keeping this one on until a preferred display returns"
            ),
            OutputPolicy::Covered => warn!(
                off = ?selection.unlit,
                "the saved preferences turn off every connected display and the lid \
                 covers the built-in panel; waiting for the lid to open or another display"
            ),
        }
    }
}

#[cfg(test)]
#[path = "output_policy/tests.rs"]
mod tests;

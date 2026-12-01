//! Action and display state for the previous owner's clearance diagnostics.
use companion_protocol::{OwnerLocation, OwnerWaitReason, Reply, Request};

pub struct View {
    reason: OwnerWaitReason,
    available: bool,
    location: LocateState,
}

enum LocateState {
    Idle,
    Pending,
    Unavailable,
    Located(OwnerLocation),
}

impl View {
    pub fn status(&self) -> &'static str {
        match self.reason {
            OwnerWaitReason::AwaitingRelease => {
                "Eva is still in the previous window, waiting for it to clear."
            }
            OwnerWaitReason::Disconnected => {
                "The previous window disconnected. Eva is waiting for proof that its body was cleared."
            }
        }
    }

    pub fn locator_available(&self) -> bool {
        self.available
    }

    pub fn can_locate(&self) -> bool {
        self.available && !matches!(self.location, LocateState::Pending)
    }

    pub fn location_text(&self) -> Option<String> {
        match &self.location {
            LocateState::Idle if self.available => None,
            LocateState::Idle | LocateState::Unavailable => {
                Some("The previous window's location is unavailable.".into())
            }
            LocateState::Pending => Some("Locating the previous Eva window…".into()),
            LocateState::Located(location) => {
                let mut fields = vec!["Previous Eva window".to_owned()];
                if !location.workspaces.is_empty() {
                    let numbers = location
                        .workspaces
                        .iter()
                        .map(u8::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    let label = if location.workspaces.len() == 1 {
                        "Workspace"
                    } else {
                        "Workspaces"
                    };
                    fields.push(format!("{label} {numbers}"));
                }
                if let Some(output) = &location.output {
                    fields.push(format!("Display {output}"));
                }
                Some(fields.join(" · "))
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Diagnostics {
    revision: u64,
    view: Option<View>,
}

impl Diagnostics {
    pub fn view(&self) -> Option<&View> {
        self.view.as_ref()
    }

    pub fn dismiss(&mut self) {
        self.view = None;
    }

    pub fn observe(&mut self, reply: Reply) {
        match reply {
            Reply::OwnerDiagnostics {
                revision,
                wait,
                can_locate,
            } if revision > self.revision => {
                self.revision = revision;
                self.view = wait.map(|reason| View {
                    reason,
                    available: can_locate,
                    location: LocateState::Idle,
                });
            }
            Reply::OwnerLocationResult { revision, location } if revision == self.revision => {
                if let Some(view) = self.view.as_mut().filter(|view| {
                    view.locator_available() && matches!(view.location, LocateState::Pending)
                }) {
                    view.location = location
                        .filter(OwnerLocation::valid)
                        .map_or(LocateState::Unavailable, LocateState::Located);
                }
            }
            _ => {}
        }
    }

    pub fn locate(&mut self) -> Result<Request, &'static str> {
        let view = self
            .view
            .as_mut()
            .filter(|view| view.can_locate())
            .ok_or("The previous Eva window cannot be located now.")?;
        view.location = LocateState::Pending;
        Ok(Request::LocatePreviousOwner {
            revision: self.revision,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(revision: u64, wait: Option<OwnerWaitReason>) -> Reply {
        Reply::OwnerDiagnostics {
            revision,
            wait,
            can_locate: wait.is_some(),
        }
    }

    fn location(revision: u64, workspaces: Vec<u8>) -> Reply {
        Reply::OwnerLocationResult {
            revision,
            location: Some(OwnerLocation {
                workspaces,
                output: Some("DP-2".into()),
            }),
        }
    }

    #[test]
    fn only_an_explicit_current_lookup_can_show_a_location() {
        let mut diagnostics = Diagnostics::default();
        diagnostics.observe(state(1, Some(OwnerWaitReason::AwaitingRelease)));
        diagnostics.observe(location(1, vec![1]));
        assert!(diagnostics.view().unwrap().location_text().is_none());
        assert_eq!(
            diagnostics.locate().unwrap(),
            Request::LocatePreviousOwner { revision: 1 }
        );
        diagnostics.observe(state(1, Some(OwnerWaitReason::AwaitingRelease)));
        assert!(diagnostics.locate().is_err());
        diagnostics.observe(location(2, vec![4]));
        assert!(!diagnostics.view().unwrap().can_locate());
        diagnostics.observe(location(1, vec![1, 4]));
        assert_eq!(
            diagnostics.view().unwrap().location_text().as_deref(),
            Some("Previous Eva window · Workspaces 1, 4 · Display DP-2")
        );
        assert!(diagnostics.view().unwrap().can_locate());
    }

    #[test]
    fn clearance_and_withdrawal_cannot_reopen_a_stale_locator() {
        let mut diagnostics = Diagnostics::default();
        diagnostics.observe(state(3, Some(OwnerWaitReason::Disconnected)));
        diagnostics.locate().unwrap();
        diagnostics.dismiss();
        diagnostics.observe(state(3, Some(OwnerWaitReason::Disconnected)));
        diagnostics.observe(location(3, vec![4]));
        assert!(diagnostics.view().is_none());
        diagnostics.observe(state(4, Some(OwnerWaitReason::AwaitingRelease)));
        diagnostics.locate().unwrap();
        diagnostics.observe(state(5, None));
        diagnostics.observe(location(4, vec![1]));
        assert!(diagnostics.locate().is_err());
        assert!(diagnostics.view().is_none());
    }

    #[test]
    fn malformed_desktop_location_is_unavailable() {
        let mut diagnostics = Diagnostics::default();
        diagnostics.observe(state(1, Some(OwnerWaitReason::AwaitingRelease)));
        diagnostics.locate().unwrap();
        diagnostics.observe(location(1, vec![3, 3]));
        assert_eq!(
            diagnostics.view().unwrap().location_text().as_deref(),
            Some("The previous window's location is unavailable.")
        );
    }
}

//! Shared provider settings and per-turn model selection.
use crate::work_card::DialogueStatus;
use companion_protocol::{
    provider::{
        CloudMode, ConnectionPhase, ConnectionTestView, CredentialStatus, ModelRole, ModelView,
        ProviderView,
    },
    ContextRef, Reply, Request, SelectionEvidence,
};

#[derive(Default)]
pub struct ProviderCard {
    view: Option<ProviderView>,
    test: Option<ConnectionTestView>,
    revision: u64,
}

impl ProviderCard {
    pub fn view(&self) -> Option<&ProviderView> {
        self.view.as_ref()
    }

    pub fn test(&self) -> Option<&ConnectionTestView> {
        self.test.as_ref()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn observe(&mut self, reply: &Reply) -> bool {
        match reply {
            Reply::ProviderState { view } => {
                if self.view.as_ref() != Some(view) {
                    self.view = Some(view.clone());
                    self.revision = self.revision.wrapping_add(1);
                }
            }
            Reply::ProviderCheckResult { view } => {
                self.test = Some(view.clone());
                self.revision = self.revision.wrapping_add(1);
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn disconnect(&mut self) {
        if self.view.take().is_some() | self.test.take().is_some() {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub fn dialogue(
        &self,
        role: ModelRole,
        turn_id: String,
        context: ContextRef,
        text: String,
        approved_selection: Option<SelectionEvidence>,
    ) -> Result<Request, &'static str> {
        if role == ModelRole::Work {
            return Ok(Request::DialogueStart {
                turn_id,
                context,
                text,
                approved_selection,
            });
        }
        if !self.view.as_ref().is_some_and(|view| {
            view.mode != CloudMode::Local && view.models.iter().any(|model| model.role == role)
        }) {
            return Err("That model choice is unavailable.");
        }
        Ok(Request::DialogueStartRouted {
            turn_id,
            context,
            text,
            approved_selection,
            role,
        })
    }
}

pub fn role_label(role: ModelRole) -> &'static str {
    match role {
        ModelRole::Fast => "Quick answer",
        ModelRole::Work => "Work",
        ModelRole::Deep => "Deep analysis",
    }
}

pub fn mode_label(mode: CloudMode) -> &'static str {
    match mode {
        CloudMode::Local => "Local companion",
        CloudMode::OnDemand => "Cloud on demand",
        CloudMode::Limited => "Limited proactive suggestions",
    }
}

pub fn model_label(model: &ModelView) -> String {
    format!(
        "{} · {} · ${:.2}/${:.2} per 1M input/output tokens",
        role_label(model.role),
        model.model,
        model.input_micro_usd_per_mtok as f64 / 1_000_000.,
        model.output_micro_usd_per_mtok as f64 / 1_000_000.,
    )
}

pub fn provider_summary(view: &ProviderView) -> String {
    let credential = match view.credential_status {
        CredentialStatus::Unchecked if view.credential_source.is_some() => {
            "Credential check available"
        }
        CredentialStatus::Unchecked => "No provider is configured",
        CredentialStatus::Available => "Credential available",
        CredentialStatus::Missing => "Credential missing",
        CredentialStatus::Unsafe => "Credential file permissions need attention",
        CredentialStatus::Unavailable => "Credential store unavailable",
    };
    let mut status = format!("{} · {credential}", mode_label(view.mode));
    if view.maximum_mode == CloudMode::Local {
        return status;
    }
    status.push_str(&format!(
        "\nLocal budget available today ${:.4}",
        view.remaining_today_micro_usd as f64 / 1_000_000.,
    ));
    if let Some(month) = view.remaining_month_micro_usd {
        status.push_str(&format!(" · this month ${:.4}", month as f64 / 1_000_000.));
    }
    if view.unknown_billing > 0 {
        status.push_str(&format!(
            "\nUsage pending for {} request(s)",
            view.unknown_billing
        ));
    }
    status
}

pub fn connection_summary(view: &ConnectionTestView) -> String {
    if view.phase == ConnectionPhase::Checking {
        return format!("Checking {}…", role_label(view.role));
    }
    let mut message = match view.status.as_str() {
        "connected" => format!("{} connection verified", role_label(view.role)),
        "credential_available" => "Credential available locally".into(),
        _ => DialogueStatus::from_wire(&view.status).text.to_owned(),
    };
    if let Some(amount) = view.estimated_micro_usd {
        let label = if view.usage_reported {
            "Local cost estimate"
        } else {
            "Usage unknown, reserved"
        };
        message.push_str(&format!("\n{label} ${:.6}", amount as f64 / 1_000_000.));
    }
    message
}

//! Provider selection for structured conversations. Construction never launches a process.

use agent_client_protocol::{AcpAgent, AcpAgentConfig};

use super::{
    Adapter, AdapterError, ProviderId, SendIntent, StartSpec,
    antigravity::AntigravityAdapter,
    claude::{ClaudeAdapter, ClaudeLaunch},
    codex::{CodexAdapter, CodexLaunch},
    dsh::{DshAdapter, DshLaunch},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderProfile {
    id: ProviderId,
    card_kind: &'static str,
    pub messages_and_tools: bool,
    pub approval_input_edit: bool,
    pub native_question_cancel: bool,
    fixture_command: (&'static str, &'static str),
    pub active_input: Option<SendIntent>,
    pub active_input_reason: &'static str,
    pub queue_reason: &'static str,
}

impl ProviderProfile {
    pub(super) const fn new(
        id: ProviderId,
        card_kind: &'static str,
        approval_input_edit: bool,
        native_question_cancel: bool,
        fixture_command: (&'static str, &'static str),
        active_input: Option<SendIntent>,
        active_input_reason: &'static str,
        queue_reason: &'static str,
    ) -> Self {
        Self {
            id,
            card_kind,
            messages_and_tools: true,
            approval_input_edit,
            native_question_cancel,
            fixture_command,
            active_input,
            active_input_reason,
            queue_reason,
        }
    }

    const SUPPORTED: [Self; 4] = [
        ClaudeAdapter::PROFILE,
        CodexAdapter::PROFILE,
        AntigravityAdapter::PROFILE,
        DshAdapter::PROFILE,
    ];

    pub fn for_provider(id: ProviderId) -> Result<Self, AdapterError> {
        Self::SUPPORTED
            .into_iter()
            .find(|profile| profile.id == id)
            .ok_or_else(|| AdapterError::unsupported("此 provider 尚未接入会话界面"))
    }

    pub fn for_card_kind(kind: &str) -> Result<Self, AdapterError> {
        Self::SUPPORTED
            .into_iter()
            .find(|profile| profile.card_kind == kind)
            .ok_or_else(|| AdapterError::unsupported("此类卡片尚未接入会话界面"))
    }

    pub fn id(self) -> ProviderId {
        self.id
    }

    pub fn card_kind(self) -> &'static str {
        self.card_kind
    }

    pub fn send_intent(self, root_running: bool) -> Result<SendIntent, AdapterError> {
        if root_running {
            self.active_input
                .ok_or_else(|| AdapterError::unsupported(self.active_input_reason))
        } else {
            Ok(SendIntent::NewTurn)
        }
    }

    #[cfg(feature = "conversation-fake")]
    pub fn fixture_commands(self) -> Vec<super::CommandDescriptor> {
        let (name, description) = self.fixture_command;
        vec![super::CommandDescriptor {
            name: name.into(),
            description: description.into(),
        }]
    }
}

/// The feature alone makes fixtures available. The local test process must also opt in.
pub fn fixtures_enabled() -> bool {
    cfg!(all(feature = "conversation-fake", debug_assertions))
        && std::env::var_os("MATOU_CONVERSATION_FIXTURES").is_some_and(|value| value == "1")
}

#[cfg(feature = "conversation-fake")]
pub fn fixture_adapter(
    spec: &StartSpec,
    resume: Option<&str>,
    events: Vec<super::ConversationEvent>,
) -> Result<super::fake::FakeAdapter, AdapterError> {
    let profile = ProviderProfile::for_provider(spec.provider)?;
    Ok(super::fake::FakeAdapter::for_provider(
        spec, profile, resume, events,
    ))
}

/// Explicit construction for a future real-provider caller. The desktop fixture path
/// never calls this factory or reads the account configuration.
pub fn real_adapter(spec: StartSpec) -> Result<Box<dyn Adapter>, AdapterError> {
    let provider = ProviderProfile::for_provider(spec.provider)?.id();
    Ok(match provider {
        ProviderId::Claude => Box::new(ClaudeAdapter::new(
            ClaudeLaunch {
                executable: "claude".into(),
                args: Vec::new(),
                env: Default::default(),
                inherit_env: true,
            },
            spec,
        )),
        ProviderId::Codex => Box::new(CodexAdapter::new(CodexLaunch::default(), spec)),
        ProviderId::Antigravity => Box::new(AntigravityAdapter::new(
            AcpAgent::new(AcpAgentConfig::new("agy").arg("acp")),
            spec,
        )),
        ProviderId::Dsh => Box::new(DshAdapter::new(DshLaunch::default(), spec)),
    })
}

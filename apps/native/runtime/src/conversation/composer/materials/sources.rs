use super::*;

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Group {
    Same,
    Other,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    User,
    Assistant,
}

/// Owner supplies only visible root Q/A text, never raw history or tool payloads.
/// read/share must be recomputed for this user, source and exact target.
#[derive(Clone)]
pub(crate) struct Source {
    pub id: String,
    pub card: String,
    pub title: String,
    pub provider: ProviderId,
    pub user: String,
    pub workspace: String,
    pub account: String,
    pub read: bool,
    pub share: bool,
    pub messages: Vec<Message>,
}
#[derive(Clone)]
pub(crate) struct Message {
    pub id: String,
    pub version: u64,
    pub role: Role,
    pub text: String,
}
pub(crate) struct Candidate {
    pub id: String,
    pub title: String,
    pub provider: ProviderId,
    pub card: String,
}

pub(crate) fn allowed(t: &Target, s: &Source, g: Group) -> bool {
    t.valid()
        && s.read
        && s.share
        && s.user == t.user
        && s.workspace == t.workspace
        && known(&s.account)
        && known(&s.id)
        && known(&s.card)
        && s.card != t.card
        && s.id != t.session
        && match g {
            Group::Same => s.provider == t.provider && s.account == t.account,
            Group::Other => s.provider != t.provider,
        }
}
pub(crate) fn candidates(
    ctx: &Context,
    sources: &[Source],
    group: Group,
    query: &str,
) -> Vec<Candidate> {
    let query = query.to_lowercase();
    sources
        .iter()
        .filter(|s| allowed(&ctx.target, s, group))
        .filter(|s| s.title.to_lowercase().contains(&query))
        .map(|s| Candidate {
            id: s.id.clone(),
            title: s.title.clone(),
            provider: s.provider,
            card: s.card.clone(),
        })
        .collect()
}

pub(super) fn quote(
    ctx: &Context,
    sources: &[Source],
    id: &str,
    group: Group,
    ids: &mut Vec<String>,
) -> Result<(Summary, Value, Vec<u8>), Error> {
    let mut matching = sources
        .iter()
        .filter(|s| s.id == id && allowed(&ctx.target, s, group));
    let s = matching.next().ok_or(Error::Denied)?;
    if matching.next().is_some() {
        return Err(Error::Denied);
    }
    let mut seen = std::collections::HashSet::new();
    let visible: Vec<_> = s.messages.iter().filter(|m| known(&m.text)).collect();
    if visible.iter().any(|m| !known(&m.id) || !seen.insert(&m.id)) {
        return Err(Error::Changed);
    }
    let selected = if ids.is_empty() {
        let start = visible
            .iter()
            .rposition(|m| m.role == Role::User)
            .unwrap_or(visible.len().saturating_sub(1));
        &visible[start..]
    } else {
        &visible[..]
    };
    let mut versions = vec![];
    let mut parts = vec![];
    for m in selected
        .iter()
        .filter(|m| ids.is_empty() || ids.contains(&m.id))
    {
        versions.push((&m.id, m.version));
        let role = match m.role {
            Role::User => "提问",
            Role::Assistant => "答复",
        };
        parts.push(format!("{role}：{}", m.text));
    }
    if parts.is_empty() || (!ids.is_empty() && parts.len() != ids.len()) {
        return Err(Error::Denied);
    }
    let name = format!("{:?} · {} · {}", s.provider, s.title, s.card);
    let text = format!("引用自 {name}\n{}", parts.join("\n"));
    if ids.is_empty() {
        ids.extend(versions.iter().map(|(id, _)| (*id).clone()));
    }
    let proof = serde_json::to_vec(&(&s.card, &s.account, s.provider, versions))
        .map_err(|_| Error::Changed)?;
    Ok((
        Summary {
            name,
            kind: "对话选段",
            count: parts.len(),
            bytes: text.len(),
            text: Some(text.clone()),
        },
        literal(ctx, text)?,
        proof,
    ))
}

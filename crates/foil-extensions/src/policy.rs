//! Permission rules for tools: the user's JSON file and the grants held only in memory.
//!
//! A rule never widens what a package declares; callers ask only about declared capabilities.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

pub use foil_registry::packs::tools::Capability;
use foil_registry::packs::tools::{CommandKey, ToolId, UniqueMap};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Revision;

/// The name of the rules file inside Foil's configuration directory.
pub const POLICY_FILE: &str = "extension-permissions.json";
const MAX_POLICY_BYTES: usize = 256 * 1024;
const VERSION: u64 = 1;

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("The permission rules are larger than 256 KiB.")]
    TooLarge,
    // The offending text is untrusted input, so only its position is reported.
    #[error("The permission rules are not valid (line {line}, column {column}).")]
    Invalid { line: usize, column: usize },
    #[error("The permission rules use unsupported version {0}.")]
    Version(u64),
    #[error("The permission rules changed on disk.")]
    Conflict,
    #[error("The permission rules file could not be accessed: {0}")]
    Io(#[from] io::Error),
}

impl From<serde_json::Error> for PolicyError {
    fn from(error: serde_json::Error) -> Self {
        Self::Invalid {
            line: error.line(),
            column: error.column(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
// Through `String`, so that `{"ask": null}` is not taken for `"ask"`.
#[serde(into = "&'static str", try_from = "String")]
pub enum Rule {
    Ask,
    Allow,
    Deny,
}

impl From<Rule> for &'static str {
    fn from(rule: Rule) -> Self {
        match rule {
            Rule::Ask => "ask",
            Rule::Allow => "allow",
            Rule::Deny => "deny",
        }
    }
}

impl TryFrom<String> for Rule {
    type Error = &'static str;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        match name.as_str() {
            "ask" => Ok(Self::Ask),
            "allow" => Ok(Self::Allow),
            "deny" => Ok(Self::Deny),
            _ => Err("unknown rule"),
        }
    }
}

/// How long the user's answer to a permission question lasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifetime {
    /// One invocation and its unapproved proposal; the invocation holds it.
    Once,
    /// While this song stays open; [`Grants`] holds it.
    Song,
    /// A command rule in the file.
    Always,
}

/// What a rule applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    All,
    Extension(ToolId),
    Command(CommandKey),
}

impl Scope {
    fn covers(&self, command: &CommandKey) -> bool {
        match self {
            Self::All => true,
            Self::Extension(id) => command.tool_id() == id.as_str(),
            Self::Command(key) => command == key,
        }
    }
}

/// The level of the rules that decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The global default, including when nothing is set anywhere.
    Default,
    Extension,
    Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub rule: Rule,
    pub origin: Origin,
}

/// A change that only forbids, so it can be applied to any version of the rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Restriction {
    /// The rule written at exactly `Scope`, unless it would permit more than what is there.
    Rule(Scope, Capability, Option<Rule>),
    /// Everything `scope` permits, at it and below it, asks again or denies `denied`.
    Revoke {
        scope: Scope,
        denied: BTreeSet<Capability>,
    },
}

type Rules = BTreeMap<Capability, Rule>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    defaults: Rules,
    extensions: BTreeMap<ToolId, Rules>,
    commands: BTreeMap<CommandKey, Rules>,
}

#[derive(Deserialize)]
struct Header {
    version: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    #[serde(rename = "version")]
    _version: u64,
    #[serde(default)]
    defaults: UniqueMap<Capability, Rule>,
    #[serde(default)]
    extensions: UniqueMap<ToolId, UniqueMap<Capability, Rule>>,
    #[serde(default)]
    commands: UniqueMap<CommandKey, UniqueMap<Capability, Rule>>,
}

#[derive(Serialize)]
struct Written<'a> {
    version: u64,
    defaults: &'a Rules,
    extensions: &'a BTreeMap<ToolId, Rules>,
    commands: &'a BTreeMap<CommandKey, Rules>,
}

impl Policy {
    pub fn parse(bytes: &[u8]) -> Result<Self, PolicyError> {
        if bytes.len() > MAX_POLICY_BYTES {
            return Err(PolicyError::TooLarge);
        }
        // Derived `Deserialize` would also take an array for a struct.
        if bytes.trim_ascii_start().first() != Some(&b'{') {
            return Err(PolicyError::Invalid { line: 1, column: 1 });
        }
        // A newer file may have fields this version does not know, so the version comes first.
        let Header { version } = serde_json::from_slice(bytes)?;
        if version != VERSION {
            return Err(PolicyError::Version(version));
        }
        let document: Document = serde_json::from_slice(bytes)?;
        Ok(Self {
            defaults: document.defaults.0,
            extensions: flatten(document.extensions),
            commands: flatten(document.commands),
        })
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, PolicyError> {
        let mut bytes = serde_json::to_vec_pretty(&Written {
            version: VERSION,
            defaults: &self.defaults,
            extensions: &self.extensions,
            commands: &self.commands,
        })?;
        bytes.push(b'\n');
        if bytes.len() > MAX_POLICY_BYTES {
            return Err(PolicyError::TooLarge);
        }
        Ok(bytes)
    }

    /// A deny at any level wins and names the broadest such level. Otherwise the narrowest
    /// rule wins, and `ask` applies when there is none.
    pub fn resolve(&self, command: &CommandKey, capability: Capability) -> Decision {
        let levels = [
            (Origin::Default, Some(&self.defaults)),
            (Origin::Extension, self.extensions.get(command.tool_id())),
            (Origin::Command, self.commands.get(command)),
        ];
        let mut decision = Decision {
            rule: Rule::Ask,
            origin: Origin::Default,
        };
        for (origin, rules) in levels {
            if let Some(&rule) = rules.and_then(|rules| rules.get(&capability)) {
                decision = Decision { rule, origin };
                if rule == Rule::Deny {
                    break;
                }
            }
        }
        decision
    }

    /// The rule written at exactly `scope`; `None` inherits.
    pub fn rule(&self, scope: &Scope, capability: Capability) -> Option<Rule> {
        let rules = match scope {
            Scope::All => Some(&self.defaults),
            Scope::Extension(id) => self.extensions.get(id),
            Scope::Command(key) => self.commands.get(key),
        };
        rules?.get(&capability).copied()
    }

    /// Writes the rule at `scope`; `None` removes it, so that the scope inherits.
    pub fn set(&mut self, scope: &Scope, capability: Capability, rule: Option<Rule>) {
        match scope {
            Scope::All => set_rule(&mut self.defaults, capability, rule),
            Scope::Extension(id) => set_entry(&mut self.extensions, id, capability, rule),
            Scope::Command(key) => set_entry(&mut self.commands, key, capability, rule),
        }
    }

    /// The rules of `next` that forbid more than these, at every scope either one mentions.
    pub fn restrictions(&self, next: &Self) -> Vec<Restriction> {
        let extensions: BTreeSet<_> = self
            .extensions
            .keys()
            .chain(next.extensions.keys())
            .collect();
        let commands: BTreeSet<_> = self.commands.keys().chain(next.commands.keys()).collect();
        let scopes = std::iter::once(Scope::All)
            .chain(extensions.into_iter().cloned().map(Scope::Extension))
            .chain(commands.into_iter().cloned().map(Scope::Command));
        let mut changes = Vec::new();
        for scope in scopes {
            for capability in [Capability::ReadNotes, Capability::ProposeEdits] {
                let old = self.rule(&scope, capability);
                let new = next.rule(&scope, capability);
                let stricter = old != new
                    && old != Some(Rule::Deny)
                    && (matches!(new, Some(Rule::Ask | Rule::Deny)) || old == Some(Rule::Allow));
                if stricter {
                    changes.push(Restriction::Rule(scope.clone(), capability, new));
                }
            }
        }
        changes
    }

    /// Narrows these rules by `restriction`. Never permits more than they did.
    pub fn restrict(&mut self, restriction: &Restriction) {
        match restriction {
            Restriction::Rule(scope, capability, rule) => {
                let loosens = match self.rule(scope, *capability) {
                    Some(Rule::Deny) => true,
                    current => rule.is_none() && current != Some(Rule::Allow),
                };
                if !loosens {
                    self.set(scope, *capability, *rule);
                }
            }
            Restriction::Revoke { scope, denied } => {
                for capability in [Capability::ReadNotes, Capability::ProposeEdits] {
                    if self.rule(scope, capability) != Some(Rule::Deny) {
                        let rule = if denied.contains(&capability) {
                            Rule::Deny
                        } else {
                            Rule::Ask
                        };
                        self.set(scope, capability, Some(rule));
                    }
                }
                // A narrower allow would keep permitting what was just withdrawn. The file may
                // hold rules for tools that are not added, so its own entries are followed.
                let extensions = self
                    .extensions
                    .values_mut()
                    .filter(|_| *scope == Scope::All);
                let commands = self
                    .commands
                    .iter_mut()
                    .filter(|(key, _)| !matches!(scope, Scope::Command(_)) && scope.covers(key))
                    .map(|(_, rules)| rules);
                for rule in extensions
                    .chain(commands)
                    .flat_map(|rules| rules.values_mut())
                {
                    if *rule == Rule::Allow {
                        *rule = Rule::Ask;
                    }
                }
            }
        }
    }
}

fn flatten<K: Ord>(map: UniqueMap<K, UniqueMap<Capability, Rule>>) -> BTreeMap<K, Rules> {
    map.0
        .into_iter()
        .map(|(key, rules)| (key, rules.0))
        .collect()
}

fn set_rule(rules: &mut Rules, capability: Capability, rule: Option<Rule>) {
    match rule {
        Some(rule) => {
            rules.insert(capability, rule);
        }
        None => {
            rules.remove(&capability);
        }
    }
}

fn set_entry<K: Ord + Clone>(
    map: &mut BTreeMap<K, Rules>,
    key: &K,
    capability: Capability,
    rule: Option<Rule>,
) {
    if let Some(rules) = map.get_mut(key) {
        set_rule(rules, capability, rule);
        if rules.is_empty() {
            map.remove(key);
        }
    } else if let Some(rule) = rule {
        map.insert(key.clone(), Rules::from([(capability, rule)]));
    }
}

/// The rules file, replaced only if it still holds what the writer last read.
#[derive(Clone, Debug)]
pub struct PolicyStore {
    path: PathBuf,
}

impl PolicyStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The rules and the revision of the file; a missing file has no rules and no revision.
    /// An error means that no tool may run or apply until a later load succeeds.
    pub fn load(&self) -> Result<(Policy, Option<Revision>), PolicyError> {
        match crate::bounded(&self.path, MAX_POLICY_BYTES)? {
            Some(bytes) => Ok((Policy::parse(&bytes)?, Some(Revision::of(&bytes)))),
            None => Ok((Policy::default(), None)),
        }
    }

    /// Replaces the file if its revision is still `expected`, `None` meaning that there is none.
    /// A file that cannot be read or understood is never overwritten. Writers of this type take
    /// turns; an editor that ignores the lock can still lose a write made while replacing.
    pub fn save(&self, expected: Option<Revision>, next: &Policy) -> Result<Revision, PolicyError> {
        let bytes = next.to_bytes()?;
        let _lock = self.lock()?;
        self.replace(expected, &bytes)
    }

    /// Narrows whatever the file holds now, and returns what it holds afterwards.
    pub fn restrict(
        &self,
        restrictions: &[Restriction],
    ) -> Result<(Policy, Revision), PolicyError> {
        let _lock = self.lock()?;
        let (mut policy, current) = self.load()?;
        for restriction in restrictions {
            policy.restrict(restriction);
        }
        let revision = self.replace(current, &policy.to_bytes()?)?;
        Ok((policy, revision))
    }

    /// Held until the returned file is closed.
    fn lock(&self) -> io::Result<File> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_added_extension("lock"))?;
        file.lock()?;
        Ok(file)
    }

    fn replace(&self, expected: Option<Revision>, bytes: &[u8]) -> Result<Revision, PolicyError> {
        if self
            .path
            .metadata()
            .is_ok_and(|metadata| metadata.permissions().readonly())
        {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
        }
        let staged = crate::stage(&self.path, bytes)?;
        // Compared after staging, to leave an outside editor the smallest window.
        if self.load()?.1 != expected {
            return Err(PolicyError::Conflict);
        }
        let persisted = match expected {
            Some(_) => staged.persist(&self.path),
            None => staged.persist_noclobber(&self.path),
        };
        persisted.map_err(|error| match error.error.kind() {
            io::ErrorKind::AlreadyExists => PolicyError::Conflict,
            _ => error.error.into(),
        })?;
        Ok(Revision::of(bytes))
    }
}

/// The open song a [`Lifetime::Song`] grant belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Song {
    pub project_id: Uuid,
    pub origin: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Grant {
    source: Uuid,
    command: CommandKey,
    capability: Capability,
    song: Song,
}

/// "While this song is open" answers. `source` identifies one trusted installation or
/// development folder, so a tool from another source never inherits them.
#[derive(Debug, Default)]
pub struct Grants {
    songs: BTreeSet<Grant>,
}

impl Grants {
    pub fn allow_song(
        &mut self,
        source: Uuid,
        command: CommandKey,
        capability: Capability,
        song: Song,
    ) {
        self.songs.insert(Grant {
            source,
            command,
            capability,
            song,
        });
    }

    /// Which of the `requested` capabilities the user must still be asked about. `once` holds
    /// the invocation's own answers. A denial is returned as an error and overrides any grant.
    pub fn pending(
        &self,
        policy: &Policy,
        source: Uuid,
        command: &CommandKey,
        requested: &BTreeSet<Capability>,
        song: Song,
        once: &BTreeSet<Capability>,
    ) -> Result<BTreeSet<Capability>, (Capability, Decision)> {
        let mut pending = BTreeSet::new();
        for &capability in requested {
            let decision = policy.resolve(command, capability);
            match decision.rule {
                Rule::Deny => return Err((capability, decision)),
                Rule::Allow => {}
                Rule::Ask if once.contains(&capability) => {}
                Rule::Ask => {
                    let grant = Grant {
                        source,
                        command: command.clone(),
                        capability,
                        song,
                    };
                    if !self.songs.contains(&grant) {
                        pending.insert(capability);
                    }
                }
            }
        }
        Ok(pending)
    }

    /// Drops the grants for which the rules now decide differently. Call [`Self::clear`]
    /// instead when the rules file has been deleted.
    pub fn policy_changed(&mut self, old: &Policy, new: &Policy) {
        self.songs.retain(|grant| {
            old.resolve(&grant.command, grant.capability)
                == new.resolve(&grant.command, grant.capability)
        });
    }

    pub fn revoke(&mut self, scope: &Scope) {
        self.songs.retain(|grant| !scope.covers(&grant.command));
    }

    /// For a source that was replaced, disabled, removed or closed.
    pub fn remove_source(&mut self, source: Uuid) {
        self.songs.retain(|grant| grant.source != source);
    }

    /// Drops the grants of `source` for commands or capabilities it no longer declares.
    pub fn forget(
        &mut self,
        source: Uuid,
        commands: &BTreeSet<CommandKey>,
        capabilities: &BTreeSet<Capability>,
    ) {
        self.songs.retain(|grant| {
            grant.source != source
                || !commands.contains(&grant.command) && !capabilities.contains(&grant.capability)
        });
    }

    pub fn clear(&mut self) {
        self.songs.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const READ: Capability = Capability::ReadNotes;
    const PROPOSE: Capability = Capability::ProposeEdits;

    fn command() -> CommandKey {
        "studio.transpose/upOctave".parse().unwrap()
    }

    fn scopes() -> [Scope; 3] {
        [
            Scope::All,
            Scope::Extension("studio.transpose".parse().unwrap()),
            Scope::Command(command()),
        ]
    }

    fn policy(rules: [Option<Rule>; 3]) -> Policy {
        let mut policy = Policy::default();
        for (scope, rule) in scopes().iter().zip(rules) {
            policy.set(scope, READ, rule);
        }
        policy
    }

    #[test]
    fn deny_wins_and_otherwise_the_narrowest_rule_does() {
        use Origin::{Command, Default, Extension};
        use Rule::{Allow, Ask, Deny};
        for (rules, rule, origin) in [
            ([None, None, None], Ask, Default),
            ([Some(Deny), None, Some(Allow)], Deny, Default),
            ([Some(Allow), Some(Deny), Some(Allow)], Deny, Extension),
            ([None, Some(Allow), Some(Ask)], Ask, Command),
            ([Some(Ask), None, Some(Allow)], Allow, Command),
            ([Some(Ask), Some(Allow), None], Allow, Extension),
        ] {
            assert_eq!(
                policy(rules).resolve(&command(), READ),
                Decision { rule, origin },
                "{rules:?}"
            );
        }
    }

    #[test]
    fn inherit_removes_the_entry_and_rules_round_trip() {
        let mut written = policy([Some(Rule::Ask), Some(Rule::Allow), Some(Rule::Deny)]);
        assert_eq!(
            Policy::parse(&written.to_bytes().unwrap()).unwrap(),
            written
        );
        for scope in scopes() {
            written.set(&scope, READ, None);
        }
        assert_eq!(written, Policy::default());
    }

    #[test]
    fn rejects_anything_but_the_documented_shape() {
        for text in [
            "",
            "[1,{},{},{}]",
            r#"{}"#,
            r#"{"version":1,"version":1}"#,
            r#"{"version":1,"other":{}}"#,
            r#"{"version":1,"defaults":null}"#,
            r#"{"version":1,"defaults":{"edits.propose":{"allow":null}}}"#,
            r#"{"version":1,"defaults":{"edits.propose":"yes"}}"#,
            r#"{"version":1,"defaults":{"files.read":"deny"}}"#,
            r#"{"version":1,"defaults":{"edits.propose":"deny","edits.propose":"allow"}}"#,
            r#"{"version":1,"extensions":{"not an id":{}}}"#,
            r#"{"version":1,"commands":{"studio.transpose":{}}}"#,
            r#"{"version":1,"commands":{"studio.transpose/a":{},"studio.transpose/a":{}}}"#,
        ] {
            assert!(
                matches!(
                    Policy::parse(text.as_bytes()),
                    Err(PolicyError::Invalid { .. })
                ),
                "{text}"
            );
        }
        assert!(matches!(
            Policy::parse(br#"{"version":2,"new":true}"#),
            Err(PolicyError::Version(2))
        ));
        let mut large = br#"{"version":1}"#.to_vec();
        large.resize(MAX_POLICY_BYTES + 1, b' ');
        assert!(matches!(Policy::parse(&large), Err(PolicyError::TooLarge)));
    }

    #[test]
    fn saving_does_not_overwrite_what_it_has_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = PolicyStore::new(dir.path().join("Foil").join(POLICY_FILE));
        let deny = policy([Some(Rule::Deny), None, None]);
        let first = store.save(None, &Policy::default()).unwrap();
        assert!(matches!(
            store.save(None, &deny),
            Err(PolicyError::Conflict)
        ));
        let second = store.save(Some(first), &deny).unwrap();
        assert_eq!(store.load().unwrap(), (deny.clone(), Some(second)));
        assert!(matches!(
            store.save(Some(first), &Policy::default()),
            Err(PolicyError::Conflict)
        ));

        fs::write(store.path(), "{").unwrap();
        assert!(store.load().is_err());
        assert!(store.save(Some(second), &deny).is_err());
        assert_eq!(fs::read(store.path()).unwrap(), b"{");

        fs::remove_file(store.path()).unwrap();
        assert!(matches!(
            store.save(Some(second), &deny),
            Err(PolicyError::Conflict)
        ));
        assert_eq!(store.load().unwrap(), (Policy::default(), None));
    }

    #[test]
    fn writers_from_the_same_revision_do_not_both_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(POLICY_FILE);
        let first = PolicyStore::new(path.clone())
            .save(None, &Policy::default())
            .unwrap();
        for _ in 0..20 {
            let store = PolicyStore::new(path.clone());
            let revision = store.load().unwrap().1;
            let start = std::sync::Barrier::new(2);
            let results = std::thread::scope(|threads| {
                [Rule::Allow, Rule::Deny]
                    .map(|rule| {
                        let (path, start) = (path.clone(), &start);
                        threads.spawn(move || {
                            let next = policy([Some(rule), None, None]);
                            start.wait();
                            PolicyStore::new(path).save(revision, &next)
                        })
                    })
                    .map(|thread| thread.join().unwrap())
            });
            assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
            assert!(
                results
                    .iter()
                    .any(|result| matches!(result, Err(PolicyError::Conflict)))
            );
            store
                .save(store.load().unwrap().1, &Policy::default())
                .unwrap();
        }
        assert_eq!(PolicyStore::new(path).load().unwrap().1, Some(first));
    }

    #[test]
    fn revoking_narrows_rules_of_tools_that_are_not_added() {
        let gone: CommandKey = "studio.gone/run".parse().unwrap();
        let gone_tool = Scope::Extension("studio.gone".parse().unwrap());
        let mut rules = policy([Some(Rule::Allow), Some(Rule::Allow), Some(Rule::Allow)]);
        rules.set(&gone_tool, READ, Some(Rule::Allow));
        rules.set(&Scope::Command(gone.clone()), PROPOSE, Some(Rule::Allow));
        let dir = tempfile::tempdir().unwrap();
        let store = PolicyStore::new(dir.path().join(POLICY_FILE));
        store.save(None, &rules).unwrap();

        let revoke = |scope| Restriction::Revoke {
            scope,
            denied: BTreeSet::new(),
        };
        let (one, _) = store.restrict(&[revoke(scopes()[1].clone())]).unwrap();
        assert_eq!(one.resolve(&command(), READ).rule, Rule::Ask);
        assert_eq!(one.resolve(&gone, PROPOSE).rule, Rule::Allow);

        let (all, revision) = store.restrict(&[revoke(Scope::All)]).unwrap();
        assert_eq!(all.resolve(&gone, READ).rule, Rule::Ask);
        assert_eq!(all.resolve(&gone, PROPOSE).rule, Rule::Ask);
        assert_eq!(all.rule(&gone_tool, READ), Some(Rule::Ask));
        assert_eq!(store.load().unwrap(), (all, Some(revision)));
    }

    #[test]
    fn a_read_only_file_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = PolicyStore::new(dir.path().join(POLICY_FILE));
        let first = store.save(None, &Policy::default()).unwrap();
        let mut permissions = fs::metadata(store.path()).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(store.path(), permissions).unwrap();
        assert!(matches!(
            store.save(Some(first), &policy([Some(Rule::Allow), None, None])),
            Err(PolicyError::Io(_))
        ));
        assert_eq!(store.load().unwrap(), (Policy::default(), Some(first)));
    }

    #[test]
    fn forgotten_declarations_are_asked_again_without_touching_the_rest() {
        let source = Uuid::new_v4();
        let song = Song {
            project_id: Uuid::new_v4(),
            origin: 1,
        };
        let other: CommandKey = "studio.transpose/down".parse().unwrap();
        let mut grants = Grants::default();
        for key in [command(), other.clone()] {
            grants.allow_song(source, key.clone(), READ, song);
            grants.allow_song(source, key, PROPOSE, song);
        }
        let removed = BTreeSet::from([other.clone()]);
        grants.forget(source, &removed, &BTreeSet::from([PROPOSE]));
        let pending = |key: &CommandKey| {
            grants.pending(
                &Policy::default(),
                source,
                key,
                &BTreeSet::from([READ, PROPOSE]),
                song,
                &BTreeSet::new(),
            )
        };
        assert_eq!(pending(&command()), Ok(BTreeSet::from([PROPOSE])));
        assert_eq!(pending(&other), Ok(BTreeSet::from([READ, PROPOSE])));
    }

    #[test]
    fn song_grants_stay_with_their_source_song_and_rules() {
        let requested = BTreeSet::from([READ, PROPOSE]);
        let none = BTreeSet::new();
        let source = Uuid::new_v4();
        let song = Song {
            project_id: Uuid::new_v4(),
            origin: 1,
        };
        let empty = Policy::default();
        let mut grants = Grants::default();
        grants.allow_song(source, command(), READ, song);
        let pending = |grants: &Grants, policy: &Policy, source, song| {
            grants.pending(policy, source, &command(), &requested, song, &none)
        };
        assert_eq!(
            pending(&grants, &empty, source, song),
            Ok(BTreeSet::from([PROPOSE]))
        );
        assert_eq!(
            pending(&grants, &empty, Uuid::new_v4(), song),
            Ok(requested.clone())
        );
        let reopened = Song { origin: 2, ..song };
        assert_eq!(
            pending(&grants, &empty, source, reopened),
            Ok(requested.clone())
        );

        let denied = policy([Some(Rule::Deny), None, None]);
        assert!(matches!(
            pending(&grants, &denied, source, song),
            Err((Capability::ReadNotes, _))
        ));
        // An explicit `ask` asks again, although the effective rule is unchanged.
        let ask = policy([None, None, Some(Rule::Ask)]);
        grants.policy_changed(&empty, &ask);
        assert_eq!(pending(&grants, &ask, source, song), Ok(requested.clone()));
    }
}

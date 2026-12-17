//! The vault key `K` and its recipient `R` (in memory only).

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use age::secrecy::{ExposeSecret, SecretString};
use age_core::format::{FileKey, Stanza};

use crate::{Error, Result};

/// One vault identity: the post-quantum `mlkem768x25519` (hybrid ML-KEM-768 +
/// X25519) type every vault gets, or a legacy X25519 identity kept only so
/// `ks rekey` can open pre-migration vaults — never generated, never
/// encrypted to.
enum VaultIdentity {
    Pq(age::pq::Identity),
    X25519(age::x25519::Identity),
}

impl age::Identity for VaultIdentity {
    fn unwrap_stanza(
        &self,
        stanza: &Stanza,
    ) -> Option<std::result::Result<FileKey, age::DecryptError>> {
        match self {
            Self::Pq(identity) => identity.unwrap_stanza(stanza),
            Self::X25519(identity) => identity.unwrap_stanza(stanza),
        }
    }
}

/// `true` when `keys` is one of the identity-set shapes `ks` writes:
/// `[pq]`, `[x]`, `[pq,pq]`, `[pq,x]`, `[x,x]` and `[pq,x,x]` (a
/// migration running over an interrupted legacy rotation).
fn is_vault_shape(keys: &[VaultIdentity]) -> bool {
    let is_pq = |key: &VaultIdentity| matches!(key, VaultIdentity::Pq(_));
    match keys {
        [_] => true,
        [a, b] => is_pq(a) || !is_pq(b),
        [a, b, c] => is_pq(a) && !is_pq(b) && !is_pq(c),
        _ => false,
    }
}

/// The vault key: 1–3 `age` identities (two during rotation, three only
/// while a `ks rekey` migration runs over an interrupted legacy rotation),
/// current first.
pub struct LocalKey {
    keys: Vec<VaultIdentity>,
    label: String,
}

impl LocalKey {
    /// Generates a fresh single-key vault key.
    #[must_use]
    pub fn generate() -> Self {
        Self {
            keys: vec![VaultIdentity::Pq(age::pq::Identity::generate())],
            label: new_label(),
        }
    }

    /// Parses an `age` identity file: `#` comments and blank lines are
    /// ignored, every other line must be a pq or (pre-migration) X25519
    /// identity, and the set must match a shape `ks` writes (see
    /// [`is_vault_shape`]).
    ///
    /// # Errors
    ///
    /// [`Error::Corrupt`] on bad lines or an unsupported identity set.
    pub(crate) fn from_identity_text(text: &SecretString) -> Result<Self> {
        if text.expose_secret().contains('\r') {
            return Err(Error::Corrupt {
                path: "identity file".into(),
                reason: "contains CR",
            });
        }
        let mut keys = Vec::new();
        for line in text.expose_secret().split('\n') {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let identity = if let Ok(identity) = age::pq::Identity::from_str(line) {
                VaultIdentity::Pq(identity)
            } else {
                age::x25519::Identity::from_str(line)
                    .map(VaultIdentity::X25519)
                    .map_err(|_| Error::Corrupt {
                        path: "identity file".into(),
                        reason: "line is not an age identity",
                    })?
            };
            keys.push(identity);
        }
        if !is_vault_shape(&keys) {
            return Err(Error::Corrupt {
                path: "identity file".into(),
                reason: "unsupported identity set",
            });
        }
        Ok(Self {
            keys,
            label: new_label(),
        })
    }

    /// Number of identities (`1`, `2` mid-rotation, `3` mid-migration).
    #[must_use]
    pub(crate) const fn key_count(&self) -> usize {
        self.keys.len()
    }

    /// `true` when the current identity is a legacy X25519 key — a
    /// pre-migration vault that only `ks rekey` may read.
    pub(crate) fn is_legacy(&self) -> bool {
        matches!(self.keys.first(), Some(VaultIdentity::X25519(_)))
    }

    /// Prepends a fresh current post-quantum identity — the identity
    /// file's mid-rotation form (`[pq,x,x]` when a migration runs over an
    /// interrupted legacy rotation). Consumes `self`.
    pub(crate) fn with_new_current(self) -> Self {
        let mut keys = Vec::with_capacity(self.keys.len() + 1);
        keys.push(VaultIdentity::Pq(age::pq::Identity::generate()));
        keys.extend(self.keys);
        Self {
            keys,
            label: new_label(),
        }
    }

    /// Ensures a pq current identity for a resumed rotation: prepends a
    /// fresh pq identity when the current one is legacy and reports whether
    /// the set changed. Legacy-current sets hold at most two keys, so the
    /// result is never larger than the `3` a migration needs.
    pub(crate) fn with_pq_current(self) -> (Self, bool) {
        if self.is_legacy() {
            (self.with_new_current(), true)
        } else {
            (self, false)
        }
    }

    /// The current identity alone — the identity file's post-rotation form.
    /// Consumes `self`.
    pub(crate) fn current_only(self) -> Self {
        let mut keys = self.keys;
        keys.truncate(1);
        Self {
            keys,
            label: new_label(),
        }
    }

    /// Serializes as an `age` identity file (`# ks vault key` header).
    #[must_use]
    pub(crate) fn to_identity_text(&self) -> SecretString {
        // The header is 15 bytes and a pq identity line is 77 + `\n` (an
        // X25519 line is shorter): reserving the real maximum keeps secret
        // lines out of a buffer freed by reallocation.
        let mut out = String::with_capacity(16 + 78 * self.keys.len());
        out.push_str("# ks vault key\n");
        for key in &self.keys {
            let line = match key {
                VaultIdentity::Pq(identity) => identity.to_string(),
                VaultIdentity::X25519(identity) => identity.to_string(),
            };
            out.push_str(line.expose_secret());
            out.push('\n');
        }
        SecretString::from(out)
    }
}

impl fmt::Debug for LocalKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalKey")
            .field("keys", &self.keys.len())
            .finish_non_exhaustive()
    }
}

impl age::Identity for LocalKey {
    fn unwrap_stanza(
        &self,
        stanza: &Stanza,
    ) -> Option<std::result::Result<FileKey, age::DecryptError>> {
        self.keys.iter().find_map(|key| key.unwrap_stanza(stanza))
    }
}

impl age::Recipient for LocalKey {
    /// Wraps with the current identity — always post-quantum. A legacy
    /// X25519 current is a pre-migration vault and fails closed: nothing
    /// may be written in the obsolete format.
    fn wrap_file_key(
        &self,
        file_key: &FileKey,
    ) -> std::result::Result<(Vec<Stanza>, HashSet<String>), age::EncryptError> {
        let Some(VaultIdentity::Pq(current)) = self.keys.first() else {
            return Err(age::EncryptError::Io(std::io::Error::other(
                "the vault uses the legacy X25519 format; run `ks rekey`",
            )));
        };
        let (stanzas, _) = current.to_public().wrap_file_key(file_key)?;
        Ok((stanzas, HashSet::from([self.label.clone()])))
    }
}

fn new_label() -> String {
    let bytes: [u8; 16] = rand::random();
    crate::hex(bytes)
}

#[cfg(test)]
mod tests {
    #![allow(
        deprecated,
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::panic,
        clippy::missing_assert_message,
        clippy::let_underscore_must_use,
        clippy::items_after_statements,
        clippy::shadow_unrelated,
        clippy::indexing_slicing,
        clippy::needless_collect,
        reason = "unit tests may panic on fixture setup, use terse assertions and generate legacy X25519 recipients"
    )]
    use super::*;

    /// The upstream `age` test vector: a pq identity and its recipient
    /// (`age::pq` `TEST_IDENTITY`/`TEST_RECIPIENT`).
    const TEST_IDENTITY: &str =
        "AGE-SECRET-KEY-PQ-1XX76JRALNLXDMEW0CRK45QMCCH4X06SE84UN3VPM33W6HWDX0H3SK3ZQFR";
    const TEST_RECIPIENT: &str = "age1pq1x34nzsvr0rxjsgdn8zgyhfe8j7ceq5r9rdelkjuh3y235jzxshfg87pzf5zrqtzdxz95paef6caq5aapdmwjjqpjfdyxnzr2zampc3uxy0dg4z2n2gm9su72p0pc3u0jvev55l694v78snxg3yzvcl7yda0eyytqj6a0ec477lnhcy5hzpz4zq3pxanve4cn62gqj3pjy5lqj9c6kyj4v2z8alktn8zh99970x79gjkv7522hv9kfz35zsnxhsx8wwtmu9cy3ftzjgwcp4sshn3llnylnpdsyz5jm72vefv4x5vfwytrefxg4wq3mv42wcrvkj742479zrxzpvp2p3e9fed9f0739vcu80r7ma28qfhnvlv4gfzel9q654dj3zmuvvz893azhxdvs9fxd0r7jzchzcfcs5mkyyjxhw0n2z6dvp9yn9qfdp29h0azxqyjw6v7fhyuzj7zel0uq6j9rd7wgrpz7mf5dnj43jwsgvrc8qcnhy7tu6dkdujuxzkp9xj43xe8h92ktre2a3u3s8mm5mrp9nr9pwkgtz4mdlq9hgn4fps4k57ff6wddn2fy23t47sm20r8km8sd2pcyyafnet8f0dajsrlyjeah4n3mssr6aseevuuskdvq5lzguyvpgwpta742c6698vgutzqgny8usfg0w2he7kq5vyxjd0f9hqg8xk26y9e4th0gezq92q4cpp5p2y9hf5f2cje5l0c3sa3a2qxmm38pxxvhxh99yzmfz0zk7r2s64nnwjhkfgfr3gf8xnmppcgmaykvh5sh6g7vk9790rf8ws0axmr2t7z8aae5fq2029uvcn2ghgt4fu4wgwdc0k0cz52qkvwmuzj8p8k5jgf3xzk5zmrkavjekjrpeq408xz3zxazwkc6tyfmhayrkfpjhwtz5mp8j8guqe43k2q6m2kte03vrw27y3wmqyu5etmt9dnkwcnnpmu9gz9dekfhdevf42ucshphnrk38ra6hx8w5f8q5ru0xdhrjxmwqf6cused7zc5xvq43r0zscjglpwlptpwydhqw64xz7ptjdyeyzpq2zkxtmzg29gzjpvzva4d3l0cenn9xs297wf4y4ukwrunf57xj6pm7nvrkwvtrt8hwcmgv8x7ajw7258ugf9wvkmk4052ekg87tw5vnx8nq2swyzv77v8yqlwsenvamr0zssknwts8rrhfuwj7ykysnq9jxy0uv3kuyt22djszjdtvpz6d0s0kwh8ryynddzud92emeyvvyqktd0jtj7rvvg5gch25v8smlvny3kvn5gagyz475ze2y6q466xqmz2n3hs77lddeqyta2nch5k2u5yacuk9ywnwfdzvyejnucz724hj77hrrmakm7pr3kxsrxq22ejexlud9fy2kdqmkg5yncz7jm5wv2qjk5w5kvcpqsry2yqffh2la52dxfjkjq5rzhjzeyn6dupn0qwtyv7s4lwg3xdarsdlwe2y3tujy480y7z39q259fzx6jhd2j0f5hagqpcpees7hzc2yrk5cy788uk3s7qvp5cpepx24gvws3m2g433exgwppnkjscec8qu4y9z9r7vccexjcjaen42245lmgmxmuavg9alej92322gvvyy2t6267v09ch64y0m53jff0vjj96s0ypk60hr3jw4myd6m5hpn3xjstx7tl2szhpr5qe8jj08ydjc4wy2rch2fhuy3pdfjax5awe9j99ly5hkntzz9fe5zatgjvzdd0kgtxs25njnajyf6ssekp7gelxquusn4pt25czh3scj68kq79wdn5tgm6yvm9nzavrg043x3msnygf8dweknw5jmqd0uvny6ttsn09508k0c55zfnegrm9efhxpfqdkmhh6gjtqmwze9pyyzk3tlhl53k2ykx3qheyty7saeq0d3fzv49zc0k";

    #[test]
    fn identity_text_round_trip() {
        let key = LocalKey::generate();
        let text = key.to_identity_text();
        assert!(
            text.expose_secret()
                .starts_with("# ks vault key\nAGE-SECRET-KEY-PQ-1")
        );
        let parsed = LocalKey::from_identity_text(&text).unwrap();
        assert_eq!(parsed.keys.len(), 1);
        assert!(!parsed.is_legacy());
    }

    #[test]
    fn upstream_identity_vector() {
        let text = SecretString::from(format!("{TEST_IDENTITY}\n"));
        let key = LocalKey::from_identity_text(&text).unwrap();
        let Some(VaultIdentity::Pq(identity)) = key.keys.first() else {
            panic!("vector identity must be pq");
        };
        assert_eq!(identity.to_public().to_string(), TEST_RECIPIENT);
    }

    #[test]
    fn identity_text_parse() {
        let key = LocalKey::generate().to_identity_text();
        let line = key
            .expose_secret()
            .lines()
            .last()
            .unwrap_or_default()
            .to_owned();
        let legacy = "AGE-SECRET-KEY-16FL9MGXVDNN8N6LTDFYRF7SLFEE29DV723HUVWAAZJAZFP92TQJQYUR3YG";
        for (text, ok) in [
            (format!("# c\n\n{line}\n"), true),
            (format!("{line}\n{legacy}\n"), true),
            (format!("{line}\n{line}\n{line}\n"), false),
            (format!("{line}\n{line}\n{line}\n{line}\n"), false),
            (String::from("# only comments\n\n"), false),
            (String::from("not-a-key\n"), false),
        ] {
            let is_ok = LocalKey::from_identity_text(&SecretString::from(text.clone())).is_ok();
            assert_eq!(is_ok, ok, "{text:?}");
        }
    }

    #[test]
    fn identity_shape_validation() {
        let pq = || {
            age::pq::Identity::generate()
                .to_string()
                .expose_secret()
                .to_owned()
        };
        let x = || {
            age::x25519::Identity::generate()
                .to_string()
                .expose_secret()
                .to_owned()
        };
        // every shape ks writes parses
        for keys in [
            vec![pq()],
            vec![x()],
            vec![pq(), pq()],
            vec![pq(), x()],
            vec![x(), x()],
            vec![pq(), x(), x()],
        ] {
            let text = SecretString::from(keys.join("\n"));
            assert!(LocalKey::from_identity_text(&text).is_ok());
        }
        // every other order, type mix or count is corrupt
        for keys in [
            vec![x(), pq()],
            vec![x(), x(), pq()],
            vec![x(), pq(), x()],
            vec![x(), pq(), pq()],
            vec![x(), x(), x()],
            vec![pq(), x(), pq()],
            vec![pq(), pq(), x()],
            vec![pq(), pq(), pq()],
            vec![pq(), pq(), pq(), pq()],
        ] {
            let text = SecretString::from(keys.join("\n"));
            assert!(LocalKey::from_identity_text(&text).is_err());
        }
    }

    #[test]
    fn identity_text_within_reserved_capacity() {
        // The largest possible set fits the reservation, so no secret line
        // lands in a buffer freed by reallocation.
        let key = LocalKey::generate().with_new_current().with_new_current();
        assert_eq!(key.key_count(), 3);
        assert!(key.to_identity_text().expose_secret().len() <= 16 + 78 * 3);
    }

    #[test]
    fn encryptor_rejects_second_recipient() {
        let key = LocalKey::generate();
        let other = age::pq::Identity::generate().to_public();
        let key_ref: &dyn age::Recipient = &key;
        let other_ref: &dyn age::Recipient = &other;
        assert!(age::Encryptor::with_recipients([key_ref, other_ref].into_iter()).is_err());
    }

    #[test]
    fn legacy_current_never_wraps() {
        let text = SecretString::from(
            "AGE-SECRET-KEY-16FL9MGXVDNN8N6LTDFYRF7SLFEE29DV723HUVWAAZJAZFP92TQJQYUR3YG\n",
        );
        let key = LocalKey::from_identity_text(&text).unwrap();
        assert!(key.is_legacy());
        let file_key = FileKey::new(Box::new(rand::random()));
        assert!(age::Recipient::wrap_file_key(&key, &file_key).is_err());
    }

    #[test]
    fn debug_redacts() {
        let dbg = format!("{:?}", LocalKey::generate());
        assert!(dbg.contains("LocalKey"));
        assert!(!dbg.contains("AGE-SECRET"));
    }
}

/// The session key: the vault key either lives in this process (`Local`) or
/// in the session agent (`Agent`, feature `agent`). Both implement
/// `age::Identity` and `age::Recipient` by delegation.
#[derive(Debug)]
pub enum Key {
    /// This process holds the vault key.
    Local(LocalKey),
    /// The vault key is remote, via the session agent.
    #[cfg(feature = "agent")]
    Agent(crate::agent::AgentKey),
}

impl age::Identity for Key {
    fn unwrap_stanza(
        &self,
        stanza: &Stanza,
    ) -> Option<std::result::Result<FileKey, age::DecryptError>> {
        match self {
            Self::Local(k) => k.unwrap_stanza(stanza),
            #[cfg(feature = "agent")]
            Self::Agent(k) => k.unwrap_stanza(stanza),
        }
    }

    fn unwrap_stanzas(
        &self,
        stanzas: &[Stanza],
    ) -> Option<std::result::Result<FileKey, age::DecryptError>> {
        match self {
            Self::Local(k) => k.unwrap_stanzas(stanzas),
            #[cfg(feature = "agent")]
            Self::Agent(k) => k.unwrap_stanzas(stanzas),
        }
    }
}

impl age::Recipient for Key {
    fn wrap_file_key(
        &self,
        file_key: &FileKey,
    ) -> std::result::Result<(Vec<Stanza>, HashSet<String>), age::EncryptError> {
        match self {
            Self::Local(k) => k.wrap_file_key(file_key),
            #[cfg(feature = "agent")]
            Self::Agent(k) => k.wrap_file_key(file_key),
        }
    }
}

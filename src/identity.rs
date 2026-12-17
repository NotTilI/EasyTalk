//! Identität eines Nutzers: ein X25519-Schlüsselpaar (Noise-Static-Key).
//! Der öffentliche Schlüssel ist gleichzeitig die eindeutige ID (`PeerId`).

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::path::Path;

/// Öffentlicher Schlüssel = ID einer Person.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PeerId(pub [u8; 32]);

impl PeerId {
    pub fn to_b58(&self) -> String {
        bs58::encode(self.0).into_string()
    }

    pub fn from_b58(s: &str) -> Option<Self> {
        let v = bs58::decode(s.trim()).into_vec().ok()?;
        Some(Self(v.try_into().ok()?))
    }

    /// 50 Bit aus dem Hash des Schlüssels – Grundlage des kurzen Codes.
    pub fn code_bits(&self) -> u64 {
        use sha2::{Digest, Sha256};
        let h = Sha256::new().chain_update(b"EasyTalk code v1").chain_update(self.0).finalize();
        u64::from_be_bytes(h[..8].try_into().expect("8 Bytes")) >> (64 - SHORT_CODE_BITS)
    }

    /// Kurzer Code zum Merken und Weitersagen, z. B. `K7F2Q-9XM4T`.
    pub fn short_code(&self) -> String {
        format_short_code(self.code_bits())
    }

    /// Kurzer, gut lesbarer Fingerabdruck (z. B. für die Anzeige).
    pub fn short(&self) -> String {
        let s = self.to_b58();
        s.chars().take(8).collect()
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_b58())
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({})", self.short())
    }
}

impl Serialize for PeerId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if s.is_human_readable() {
            s.serialize_str(&self.to_b58())
        } else {
            self.0.serialize(s)
        }
    }
}

impl<'de> Deserialize<'de> for PeerId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        if d.is_human_readable() {
            let s = String::deserialize(d)?;
            PeerId::from_b58(&s).ok_or_else(|| serde::de::Error::custom("ungültige PeerId"))
        } else {
            Ok(PeerId(<[u8; 32]>::deserialize(d)?))
        }
    }
}

// ---------------------------------------------------------------- kurzer Code

/// 10 Zeichen à 5 Bit. Ein passendes Schlüsselpaar zu einem fremden Code zu
/// erzeugen, bräuchte im Mittel ~10^15 Versuche – und auch dann prüft die App
/// zusätzlich Name/ID vor dem Hinzufügen.
const SHORT_CODE_BITS: u32 = 50;
/// Crockford-Base32: ohne I, L, O, U (keine Verwechslungen beim Abtippen).
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

pub fn format_short_code(bits: u64) -> String {
    let mut s = String::with_capacity(11);
    for i in 0..10 {
        let v = (bits >> (45 - i * 5)) & 31;
        if i == 5 {
            s.push('-');
        }
        s.push(ALPHABET[v as usize] as char);
    }
    s
}

/// Liest einen kurzen Code (Groß/klein egal, Bindestriche/Leerzeichen egal,
/// O→0 und I/L→1 werden toleriert).
pub fn parse_short_code(s: &str) -> Option<u64> {
    let cleaned: Vec<char> = s.trim().chars().filter(|c| !matches!(c, '-' | ' ' | '\u{2013}')).collect();
    if cleaned.len() != 10 {
        return None;
    }
    let mut bits = 0u64;
    for c in cleaned {
        let c = match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        };
        let v = ALPHABET.iter().position(|a| *a as char == c)? as u64;
        bits = (bits << 5) | v;
    }
    Some(bits)
}

/// Eigenes Schlüsselpaar.
#[derive(Clone)]
pub struct Identity {
    pub private: [u8; 32],
    pub id: PeerId,
}

/// Gespeicherte Identität. Der private Schlüssel liegt nur an den PC gebunden
/// verschlüsselt vor (`sealed`); `private` gibt es nur in alten Dateien.
#[derive(Serialize, Deserialize, Default)]
struct IdentityFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    private: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sealed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binding: Option<String>,
    public: String,
}

/// Ergebnis beim Laden der Identität.
pub enum Loaded {
    /// Vorhandene Identität dieses PCs.
    Existing,
    /// Neu erzeugt (erster Start).
    Created,
    /// Die gespeicherte Datei stammt von einem anderen PC (kopiert) und wurde
    /// beiseitegelegt; es wurde eine neue Identität erzeugt.
    ForeignReplaced,
}

impl Identity {
    pub fn generate() -> Self {
        let params: snow::params::NoiseParams = crate::net::NOISE_PARAMS.parse().expect("noise params");
        let kp = snow::Builder::new(params).generate_keypair().expect("keypair");
        let mut private = [0u8; 32];
        private.copy_from_slice(&kp.private);
        let mut public = [0u8; 32];
        public.copy_from_slice(&kp.public);
        Self { private, id: PeerId(public) }
    }

    /// Berechnet den öffentlichen Schlüssel (= ID) aus dem privaten.
    pub fn from_private(private: [u8; 32]) -> Self {
        use snow::resolvers::{CryptoResolver, DefaultResolver};
        let mut dh = DefaultResolver.resolve_dh(&snow::params::DHChoice::Curve25519).expect("x25519");
        dh.set(&private);
        let mut public = [0u8; 32];
        public.copy_from_slice(dh.pubkey());
        Self { private, id: PeerId(public) }
    }

    pub fn load_or_create(path: &Path) -> std::io::Result<(Self, Loaded)> {
        let mut foreign = false;
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(f) = serde_json::from_str::<IdentityFile>(&text) {
                if let Some(sealed) = f.sealed.as_deref().and_then(|s| URL_SAFE_NO_PAD.decode(s).ok()) {
                    match crate::account::unseal(&sealed).and_then(|p| <[u8; 32]>::try_from(p.as_slice()).ok()) {
                        Some(private) => return Ok((Self::from_private(private), Loaded::Existing)),
                        None => foreign = true,
                    }
                } else if let Some(private) = f.private.as_deref().and_then(|s| URL_SAFE_NO_PAD.decode(s).ok()) {
                    // alte, unverschlüsselte Datei: übernehmen und gebunden neu speichern
                    if let Ok(private) = <[u8; 32]>::try_from(private.as_slice()) {
                        let ident = Self::from_private(private);
                        ident.save(path)?;
                        return Ok((ident, Loaded::Existing));
                    }
                }
            }
        }
        if foreign {
            // nicht löschen – vielleicht wird die Datei auf dem richtigen PC noch gebraucht
            let _ = std::fs::rename(path, path.with_extension("foreign.json"));
        }
        let ident = Self::generate();
        ident.save(path)?;
        Ok((ident, if foreign { Loaded::ForeignReplaced } else { Loaded::Created }))
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        let f = match crate::account::seal(&self.private) {
            Some(sealed) => IdentityFile {
                sealed: Some(URL_SAFE_NO_PAD.encode(sealed)),
                binding: Some(crate::account::BINDING.into()),
                public: self.id.to_b58(),
                ..Default::default()
            },
            None => return Err(std::io::Error::other("Schlüssel konnte nicht an diesen PC gebunden werden")),
        };
        if let Some(dir) = path.parent() {
            crate::account::ensure_dir(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&f).unwrap())?;
        std::fs::rename(&tmp, path)
    }
}

/// Freundescode: enthält ID, gewählten Namen und erreichbare Adressen.
/// Wird z. B. per Messenger/E-Mail an Freunde geschickt.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FriendCode {
    pub id: PeerId,
    pub name: String,
    pub addrs: Vec<String>,
}

const CODE_PREFIX: &str = "easytalk:";

impl FriendCode {
    pub fn encode(&self) -> String {
        let bytes = postcard::to_allocvec(self).expect("encode");
        format!("{CODE_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes))
    }

    /// Findet den Code auch mitten in einem Text (z. B. einer weitergeleiteten
    /// Einladung) und über Zeilenumbrüche hinweg.
    pub fn decode(s: &str) -> Option<Self> {
        let b64 = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        let mut candidates: Vec<String> = Vec::new();
        if let Some(pos) = s.find(CODE_PREFIX) {
            let rest = s[pos + CODE_PREFIX.len()..].trim_start();
            // mit Zeilenumbrüchen/Leerzeichen dazwischen (Messenger brechen lange Codes um)
            candidates.push(rest.chars().take_while(|c| b64(*c) || c.is_whitespace()).filter(|c| b64(*c)).collect());
            // nur bis zum ersten Leerzeichen (falls danach normaler Text folgt)
            candidates.push(rest.chars().take_while(|c| b64(*c)).collect());
        } else {
            candidates.push(s.chars().filter(|c| !c.is_whitespace()).collect());
        }
        candidates.iter().find_map(|c| Self::decode_body(c))
    }

    fn decode_body(body: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(body).ok()?;
        let mut code: FriendCode = postcard::from_bytes(&bytes).ok()?;
        code.name = crate::util::clean_name(&code.name);
        code.addrs.truncate(16);
        Some(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friend_code_roundtrip() {
        let id = Identity::generate();
        let code = FriendCode {
            id: id.id,
            name: "Anna".into(),
            addrs: vec!["192.168.1.5:47800".into(), "[2001:db8::1]:47800".into()],
        };
        let s = code.encode();
        assert!(s.starts_with("easytalk:"));
        assert_eq!(FriendCode::decode(&s), Some(code.clone()));
        // Mit Leerzeichen/Zeilenumbrüchen (z. B. beim Kopieren aus Messengern)
        let broken = format!("  {}\n{}  ", &s[..20], &s[20..]);
        assert_eq!(FriendCode::decode(&broken), Some(code));
        assert!(FriendCode::decode("unsinn").is_none());
        // in einer Einladung mit Text davor und danach
        let invite = format!("Hey! Füge mich bei EasyTalk hinzu: {s} Bis gleich");
        assert_eq!(FriendCode::decode(&invite).map(|c| c.id), Some(id.id));
    }

    #[test]
    fn identity_is_sealed_and_survives_reload() {
        let dir = std::env::temp_dir().join(format!("easytalk-test-{}", rand::random::<u64>()));
        let path = dir.join("identity.json");
        let (a, l) = Identity::load_or_create(&path).unwrap();
        assert!(matches!(l, Loaded::Created));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(&URL_SAFE_NO_PAD.encode(a.private)), "privater Schlüssel darf nicht im Klartext stehen");
        assert_eq!(Identity::from_private(a.private).id, a.id);
        let (b, l) = Identity::load_or_create(&path).unwrap();
        assert!(matches!(l, Loaded::Existing));
        assert_eq!(a.id, b.id);

        // Datei von einem "anderen PC": versiegelte Daten lassen sich hier nicht öffnen
        let fake = IdentityFile { sealed: Some(URL_SAFE_NO_PAD.encode([1u8; 120])), public: a.id.to_b58(), ..Default::default() };
        std::fs::write(&path, serde_json::to_string(&fake).unwrap()).unwrap();
        let (c, l) = Identity::load_or_create(&path).unwrap();
        assert!(matches!(l, Loaded::ForeignReplaced));
        assert_ne!(c.id, a.id);
        assert!(path.with_extension("foreign.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_code_roundtrip_and_tolerance() {
        let id = Identity::generate().id;
        let code = id.short_code();
        assert_eq!(code.len(), 11);
        assert_eq!(parse_short_code(&code), Some(id.code_bits()));
        assert_eq!(parse_short_code(&code.to_lowercase().replace('-', " ")), Some(id.code_bits()));
        assert!(parse_short_code("zu kurz").is_none());
        assert!(parse_short_code("UUUUU-UUUUU").is_none(), "U gehört nicht zum Alphabet");
        // verschiedene Schlüssel -> (praktisch immer) verschiedene Codes
        assert_ne!(Identity::generate().id.code_bits(), id.code_bits());
    }

    #[test]
    fn peer_id_b58_roundtrip() {
        let id = Identity::generate().id;
        assert_eq!(PeerId::from_b58(&id.to_b58()), Some(id));
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(serde_json::from_str::<PeerId>(&json).unwrap(), id);
        let bin = postcard::to_allocvec(&id).unwrap();
        assert_eq!(postcard::from_bytes::<PeerId>(&bin).unwrap(), id);
    }
}

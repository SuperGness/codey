//! 纯标准库基础原语：集中替代 `sha2`、`uuid`、`semver`、`directories`、`arc-swap`、`chrono`，
//! 零黑盒第三方依赖，供 `codey-runtime-core` 与 `backend` 共享。

pub mod sha2 {
    use std::fmt;
    use std::ops::Deref;

    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct Sha256Output(pub [u8; 32]);

    impl Deref for Sha256Output {
        type Target = [u8];
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl AsRef<[u8]> for Sha256Output {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }

    impl From<Sha256Output> for [u8; 32] {
        fn from(value: Sha256Output) -> Self {
            value.0
        }
    }

    impl IntoIterator for Sha256Output {
        type Item = u8;
        type IntoIter = std::array::IntoIter<u8, 32>;
        fn into_iter(self) -> Self::IntoIter {
            self.0.into_iter()
        }
    }

    impl fmt::LowerHex for Sha256Output {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            for b in self.0 {
                write!(f, "{b:02x}")?;
            }
            Ok(())
        }
    }

    pub trait Digest: Sized {
        fn new() -> Self;
        fn update(&mut self, data: impl AsRef<[u8]>);
        fn finalize(self) -> Sha256Output;
        fn digest(data: impl AsRef<[u8]>) -> Sha256Output {
            let mut h = Self::new();
            h.update(data);
            h.finalize()
        }
    }

    #[derive(Clone, Debug)]
    pub struct Sha256 {
        state: [u32; 8],
        buf: [u8; 64],
        buf_len: usize,
        total_bytes: u64,
    }

    impl Default for Sha256 {
        fn default() -> Self {
            <Self as Digest>::new()
        }
    }

    impl Sha256 {
        fn compress(&mut self, block: &[u8; 64]) {
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([
                    block[i * 4],
                    block[i * 4 + 1],
                    block[i * 4 + 2],
                    block[i * 4 + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let temp1 = h
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let temp2 = s0.wrapping_add(maj);
                h = g;
                g = f;
                f = e;
                e = d.wrapping_add(temp1);
                d = c;
                c = b;
                b = a;
                a = temp1.wrapping_add(temp2);
            }
            for (dst, add) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
                *dst = dst.wrapping_add(add);
            }
        }
    }

    impl std::io::Write for Sha256 {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.update(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Digest for Sha256 {
        fn new() -> Self {
            Self {
                state: [
                    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                    0x1f83d9ab, 0x5be0cd19,
                ],
                buf: [0u8; 64],
                buf_len: 0,
                total_bytes: 0,
            }
        }

        fn update(&mut self, data: impl AsRef<[u8]>) {
            let mut input = data.as_ref();
            self.total_bytes = self.total_bytes.wrapping_add(input.len() as u64);
            if self.buf_len > 0 {
                let take = (64 - self.buf_len).min(input.len());
                self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
                self.buf_len += take;
                input = &input[take..];
                if self.buf_len == 64 {
                    let block = self.buf;
                    self.compress(&block);
                    self.buf_len = 0;
                }
            }
            while input.len() >= 64 {
                let mut block = [0u8; 64];
                block.copy_from_slice(&input[..64]);
                self.compress(&block);
                input = &input[64..];
            }
            if !input.is_empty() {
                self.buf[..input.len()].copy_from_slice(input);
                self.buf_len = input.len();
            }
        }

        fn finalize(mut self) -> Sha256Output {
            let bit_len = self.total_bytes.wrapping_mul(8);
            self.buf[self.buf_len] = 0x80;
            self.buf_len += 1;
            if self.buf_len > 56 {
                self.buf[self.buf_len..64].fill(0);
                let block = self.buf;
                self.compress(&block);
                self.buf.fill(0);
                self.buf_len = 0;
            } else {
                self.buf[self.buf_len..56].fill(0);
            }
            self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
            let block = self.buf;
            self.compress(&block);
            let mut out = [0u8; 32];
            for (i, word) in self.state.iter().enumerate() {
                out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
            }
            Sha256Output(out)
        }
    }
}

pub mod uuid {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::fmt;
    use std::str::FromStr;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
    pub struct Uuid([u8; 16]);

    #[derive(Clone, Copy)]
    pub struct Simple([u8; 16]);

    impl fmt::Display for Simple {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            for b in self.0 {
                write!(f, "{b:02x}")?;
            }
            Ok(())
        }
    }

    #[derive(Clone, Copy)]
    pub struct Builder([u8; 16]);

    impl Builder {
        pub fn from_random_bytes(mut bytes: [u8; 16]) -> Self {
            bytes[6] = (bytes[6] & 0x0f) | 0x40;
            bytes[8] = (bytes[8] & 0x3f) | 0x80;
            Self(bytes)
        }

        pub fn into_uuid(self) -> Uuid {
            Uuid(self.0)
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Error(String);

    impl fmt::Display for Error {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for Error {}

    fn fill_os_random(buf: &mut [u8]) -> bool {
        #[cfg(unix)]
        {
            use std::io::Read;
            std::fs::File::open("/dev/urandom")
                .and_then(|mut f| f.read_exact(buf))
                .is_ok()
        }
        #[cfg(windows)]
        {
            #[link(name = "advapi32")]
            unsafe extern "system" {
                fn SystemFunction036(buf: *mut u8, len: u32) -> u8;
            }
            unsafe { SystemFunction036(buf.as_mut_ptr(), buf.len() as u32) != 0 }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = buf;
            false
        }
    }

    impl Uuid {
        pub fn new_v4() -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let mut b = [0u8; 16];
            if !fill_os_random(&mut b) {
                let nanos = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos();
                let seq = SEQ.fetch_add(1, Ordering::Relaxed);
                b[..8].copy_from_slice(&(nanos as u64).to_le_bytes());
                b[8..]
                    .copy_from_slice(&(seq ^ (u64::from(std::process::id()) << 32)).to_le_bytes());
            }
            b[6] = (b[6] & 0x0f) | 0x40;
            b[8] = (b[8] & 0x3f) | 0x80;
            Self(b)
        }

        pub fn from_bytes(bytes: [u8; 16]) -> Self {
            Self(bytes)
        }

        pub fn as_bytes(&self) -> &[u8; 16] {
            &self.0
        }

        pub fn as_u128(&self) -> u128 {
            u128::from_be_bytes(self.0)
        }

        pub fn is_nil(&self) -> bool {
            self.0 == [0u8; 16]
        }

        pub fn simple(&self) -> Simple {
            Simple(self.0)
        }

        pub fn parse_str(input: &str) -> Result<Self, Error> {
            let s = input
                .strip_prefix("urn:uuid:")
                .or_else(|| input.strip_prefix("URN:UUID:"))
                .unwrap_or(input);
            let s = if s.starts_with('{') && s.ends_with('}') && s.len() == 38 {
                &s[1..37]
            } else {
                s
            };
            let bytes = s.as_bytes();
            let hex: [u8; 32] = match bytes.len() {
                32 => bytes.try_into().unwrap(),
                36 => {
                    if bytes[8] != b'-'
                        || bytes[13] != b'-'
                        || bytes[18] != b'-'
                        || bytes[23] != b'-'
                    {
                        return Err(Error(format!("invalid UUID hyphen layout: {input}")));
                    }
                    let mut out = [0u8; 32];
                    out[0..8].copy_from_slice(&bytes[0..8]);
                    out[8..12].copy_from_slice(&bytes[9..13]);
                    out[12..16].copy_from_slice(&bytes[14..18]);
                    out[16..20].copy_from_slice(&bytes[19..23]);
                    out[20..32].copy_from_slice(&bytes[24..36]);
                    out
                }
                _ => return Err(Error(format!("invalid UUID length: {input}"))),
            };
            let mut out = [0u8; 16];
            for i in 0..16 {
                let hi = hex_nibble(hex[i * 2])
                    .ok_or_else(|| Error(format!("invalid hex in UUID: {input}")))?;
                let lo = hex_nibble(hex[i * 2 + 1])
                    .ok_or_else(|| Error(format!("invalid hex in UUID: {input}")))?;
                out[i] = (hi << 4) | lo;
            }
            Ok(Self(out))
        }
    }

    fn hex_nibble(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }

    impl fmt::Display for Uuid {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            let b = self.0;
            write!(
                f,
                "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                b[0],
                b[1],
                b[2],
                b[3],
                b[4],
                b[5],
                b[6],
                b[7],
                b[8],
                b[9],
                b[10],
                b[11],
                b[12],
                b[13],
                b[14],
                b[15]
            )
        }
    }

    impl fmt::Debug for Uuid {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt::Display::fmt(self, f)
        }
    }

    impl FromStr for Uuid {
        type Err = Error;
        fn from_str(s: &str) -> Result<Self, Self::Err> {
            Self::parse_str(s)
        }
    }

    impl Serialize for Uuid {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.serialize_str(&self.to_string())
        }
    }

    impl<'de> Deserialize<'de> for Uuid {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            let raw = String::deserialize(deserializer)?;
            Self::parse_str(&raw).map_err(serde::de::Error::custom)
        }
    }
}

pub mod semver {
    use std::cmp::Ordering;
    use std::fmt;
    use std::str::FromStr;

    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct Prerelease(String);

    impl Prerelease {
        pub fn is_empty(&self) -> bool {
            self.0.is_empty()
        }
        pub fn as_str(&self) -> &str {
            &self.0
        }
    }

    impl Ord for Prerelease {
        fn cmp(&self, other: &Self) -> Ordering {
            match (self.0.is_empty(), other.0.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    let mut a = self.0.split('.');
                    let mut b = other.0.split('.');
                    loop {
                        match (a.next(), b.next()) {
                            (None, None) => return Ordering::Equal,
                            (None, Some(_)) => return Ordering::Less,
                            (Some(_), None) => return Ordering::Greater,
                            (Some(x), Some(y)) => {
                                let ord = match (x.parse::<u64>(), y.parse::<u64>()) {
                                    (Ok(nx), Ok(ny)) => nx.cmp(&ny),
                                    (Ok(_), Err(_)) => Ordering::Less,
                                    (Err(_), Ok(_)) => Ordering::Greater,
                                    (Err(_), Err(_)) => x.cmp(y),
                                };
                                if ord != Ordering::Equal {
                                    return ord;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    impl PartialOrd for Prerelease {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    #[derive(Clone, Debug, Default, Eq)]
    pub struct BuildMetadata(String);

    impl PartialEq for BuildMetadata {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }

    #[derive(Clone, Debug, Eq)]
    pub struct Version {
        pub major: u64,
        pub minor: u64,
        pub patch: u64,
        pub pre: Prerelease,
        pub build: BuildMetadata,
    }

    impl PartialEq for Version {
        fn eq(&self, other: &Self) -> bool {
            self.major == other.major
                && self.minor == other.minor
                && self.patch == other.patch
                && self.pre == other.pre
                && self.build == other.build
        }
    }

    impl Ord for Version {
        fn cmp(&self, other: &Self) -> Ordering {
            self.major
                .cmp(&other.major)
                .then_with(|| self.minor.cmp(&other.minor))
                .then_with(|| self.patch.cmp(&other.patch))
                .then_with(|| self.pre.cmp(&other.pre))
        }
    }

    impl PartialOrd for Version {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Error(String);

    impl fmt::Display for Error {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for Error {}

    fn parse_numeric_id(s: &str, allow_leading_zero: bool) -> Result<u64, Error> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error(format!("invalid numeric identifier: {s}")));
        }
        if !allow_leading_zero && s.len() > 1 && s.starts_with('0') {
            return Err(Error(format!("leading zero not allowed in semver: {s}")));
        }
        s.parse::<u64>()
            .map_err(|_| Error(format!("numeric overflow in semver: {s}")))
    }

    impl Version {
        pub fn parse(text: &str) -> Result<Self, Error> {
            let (before_build, build_raw) = match text.split_once('+') {
                Some((l, r)) => (l, Some(r)),
                None => (text, None),
            };
            let (core, pre_raw) = match before_build.split_once('-') {
                Some((l, r)) => (l, Some(r)),
                None => (before_build, None),
            };
            let mut parts = core.split('.');
            let major = parse_numeric_id(
                parts.next().ok_or_else(|| Error("missing major".into()))?,
                false,
            )?;
            let minor = parse_numeric_id(
                parts.next().ok_or_else(|| Error("missing minor".into()))?,
                false,
            )?;
            let patch = parse_numeric_id(
                parts.next().ok_or_else(|| Error("missing patch".into()))?,
                false,
            )?;
            if parts.next().is_some() {
                return Err(Error(format!("too many numeric components: {text}")));
            }
            let pre = if let Some(pre) = pre_raw {
                if pre.is_empty() {
                    return Err(Error("empty prerelease".into()));
                }
                for id in pre.split('.') {
                    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    {
                        return Err(Error(format!("invalid prerelease identifier: {id}")));
                    }
                    if id.bytes().all(|b| b.is_ascii_digit()) && id.len() > 1 && id.starts_with('0')
                    {
                        return Err(Error(format!("leading zero in prerelease: {id}")));
                    }
                }
                Prerelease(pre.to_string())
            } else {
                Prerelease(String::new())
            };
            let build = if let Some(build) = build_raw {
                if build.is_empty() {
                    return Err(Error("empty build metadata".into()));
                }
                for id in build.split('.') {
                    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    {
                        return Err(Error(format!("invalid build identifier: {id}")));
                    }
                }
                BuildMetadata(build.to_string())
            } else {
                BuildMetadata(String::new())
            };
            Ok(Self {
                major,
                minor,
                patch,
                pre,
                build,
            })
        }
    }

    impl fmt::Display for Version {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
            if !self.pre.0.is_empty() {
                write!(f, "-{}", self.pre.0)?;
            }
            if !self.build.0.is_empty() {
                write!(f, "+{}", self.build.0)?;
            }
            Ok(())
        }
    }

    impl FromStr for Version {
        type Err = Error;
        fn from_str(s: &str) -> Result<Self, Self::Err> {
            Self::parse(s)
        }
    }
}

pub mod directories {
    use std::path::{Path, PathBuf};

    fn non_empty_env_path(key: &str) -> Option<PathBuf> {
        let val = std::env::var_os(key)?;
        if val.is_empty() {
            return None;
        }
        Some(PathBuf::from(val))
    }

    fn resolve_home_dir() -> Option<PathBuf> {
        #[cfg(windows)]
        {
            non_empty_env_path("USERPROFILE").or_else(|| {
                let drive = std::env::var_os("HOMEDRIVE")?;
                let path = std::env::var_os("HOMEPATH")?;
                let mut combined = drive;
                combined.push(path);
                (!combined.is_empty()).then(|| PathBuf::from(combined))
            })
        }
        #[cfg(not(windows))]
        {
            non_empty_env_path("HOME")
        }
    }

    #[derive(Clone, Debug)]
    pub struct BaseDirs {
        home: PathBuf,
        cache: PathBuf,
        config: PathBuf,
        data: PathBuf,
        data_local: PathBuf,
    }

    impl BaseDirs {
        pub fn new() -> Option<Self> {
            let home = resolve_home_dir()?;
            #[cfg(target_os = "macos")]
            let (cache, config, data, data_local) = {
                let app_support = home.join("Library/Application Support");
                (
                    home.join("Library/Caches"),
                    app_support.clone(),
                    app_support.clone(),
                    app_support,
                )
            };
            #[cfg(windows)]
            let (cache, config, data, data_local) = {
                let roaming = non_empty_env_path("APPDATA")
                    .unwrap_or_else(|| home.join("AppData").join("Roaming"));
                let local = non_empty_env_path("LOCALAPPDATA")
                    .unwrap_or_else(|| home.join("AppData").join("Local"));
                (local.clone(), roaming.clone(), roaming, local)
            };
            #[cfg(not(any(target_os = "macos", windows)))]
            let (cache, config, data, data_local) = {
                let cache = non_empty_env_path("XDG_CACHE_HOME")
                    .filter(|p| p.is_absolute())
                    .unwrap_or_else(|| home.join(".cache"));
                let config = non_empty_env_path("XDG_CONFIG_HOME")
                    .filter(|p| p.is_absolute())
                    .unwrap_or_else(|| home.join(".config"));
                let data = non_empty_env_path("XDG_DATA_HOME")
                    .filter(|p| p.is_absolute())
                    .unwrap_or_else(|| home.join(".local/share"));
                (cache, config, data.clone(), data)
            };
            Some(Self {
                home,
                cache,
                config,
                data,
                data_local,
            })
        }

        pub fn home_dir(&self) -> &Path {
            &self.home
        }
        pub fn cache_dir(&self) -> &Path {
            &self.cache
        }
        pub fn config_dir(&self) -> &Path {
            &self.config
        }
        pub fn data_dir(&self) -> &Path {
            &self.data
        }
        pub fn data_local_dir(&self) -> &Path {
            &self.data_local
        }
    }

    #[derive(Clone, Debug)]
    pub struct UserDirs {
        home: PathBuf,
        desktop: Option<PathBuf>,
    }

    impl UserDirs {
        pub fn new() -> Option<Self> {
            let home = resolve_home_dir()?;
            let desktop = Some(home.join("Desktop"));
            Some(Self { home, desktop })
        }

        pub fn home_dir(&self) -> &Path {
            &self.home
        }

        pub fn desktop_dir(&self) -> Option<&Path> {
            self.desktop.as_deref()
        }
    }

    #[derive(Clone, Debug)]
    pub struct ProjectDirs {
        config: PathBuf,
        data: PathBuf,
        data_local: PathBuf,
        cache: PathBuf,
    }

    impl ProjectDirs {
        pub fn from(qualifier: &str, organization: &str, application: &str) -> Option<Self> {
            let base = BaseDirs::new()?;
            #[cfg(target_os = "macos")]
            let (config, data, data_local, cache) = {
                let mut parts = Vec::new();
                if !qualifier.is_empty() {
                    parts.push(qualifier);
                }
                if !organization.is_empty() {
                    parts.push(organization);
                }
                if !application.is_empty() {
                    parts.push(application);
                }
                let bundle = parts.join(".");
                let app_support = base.config_dir().join(&bundle);
                (
                    app_support.clone(),
                    app_support.clone(),
                    app_support,
                    base.cache_dir().join(&bundle),
                )
            };
            #[cfg(windows)]
            let (config, data, data_local, cache) = {
                let _ = qualifier;
                let mut rel = PathBuf::new();
                if !organization.is_empty() {
                    rel.push(organization);
                }
                if !application.is_empty() {
                    rel.push(application);
                }
                let roaming = base.data_dir().join(&rel);
                let local = base.data_local_dir().join(&rel);
                (
                    roaming.join("config"),
                    roaming.join("data"),
                    local.join("data"),
                    local.join("cache"),
                )
            };
            #[cfg(not(any(target_os = "macos", windows)))]
            let (config, data, data_local, cache) = {
                let _ = (qualifier, organization);
                let app = application.to_ascii_lowercase().replace(' ', "");
                (
                    base.config_dir().join(&app),
                    base.data_dir().join(&app),
                    base.data_local_dir().join(&app),
                    base.cache_dir().join(&app),
                )
            };
            Some(Self {
                config,
                data,
                data_local,
                cache,
            })
        }

        pub fn config_dir(&self) -> &Path {
            &self.config
        }
        pub fn data_dir(&self) -> &Path {
            &self.data
        }
        pub fn data_local_dir(&self) -> &Path {
            &self.data_local
        }
        pub fn cache_dir(&self) -> &Path {
            &self.cache
        }
    }
}

pub mod arc_swap {
    use std::sync::{Arc, RwLock};

    #[derive(Debug)]
    pub struct ArcSwap<T>(RwLock<Arc<T>>);

    impl<T> ArcSwap<T> {
        pub fn new(val: Arc<T>) -> Self {
            Self(RwLock::new(val))
        }
        pub fn from_pointee(val: T) -> Self {
            Self::new(Arc::new(val))
        }
        pub fn load(&self) -> Arc<T> {
            Arc::clone(&self.0.read().unwrap_or_else(|e| e.into_inner()))
        }
        pub fn load_full(&self) -> Arc<T> {
            self.load()
        }
        pub fn store(&self, val: Arc<T>) {
            *self.0.write().unwrap_or_else(|e| e.into_inner()) = val;
        }
        pub fn swap(&self, val: Arc<T>) -> Arc<T> {
            let mut guard = self.0.write().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *guard, val)
        }
    }

    #[derive(Debug)]
    pub struct ArcSwapOption<T>(RwLock<Option<Arc<T>>>);

    impl<T> ArcSwapOption<T> {
        pub fn empty() -> Self {
            Self(RwLock::new(None))
        }
        pub fn new(val: Option<Arc<T>>) -> Self {
            Self(RwLock::new(val))
        }
        pub fn load(&self) -> Option<Arc<T>> {
            self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
        }
        pub fn load_full(&self) -> Option<Arc<T>> {
            self.load()
        }
        pub fn store(&self, val: Option<Arc<T>>) {
            *self.0.write().unwrap_or_else(|e| e.into_inner()) = val;
        }
        pub fn swap(&self, val: Option<Arc<T>>) -> Option<Arc<T>> {
            let mut guard = self.0.write().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *guard, val)
        }
    }
}

pub mod chrono {
    use std::cmp::Ordering;
    use std::fmt;
    use std::marker::PhantomData;
    use std::ops::{Add, Sub};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SecondsFormat {
        Secs,
        Millis,
        Nanos,
        AutoSi,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct NaiveDate {
        year: i32,
        month: u32,
        day: u32,
    }

    impl NaiveDate {
        pub fn from_ymd_opt(year: i32, month: u32, day: u32) -> Option<Self> {
            if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
                return None;
            }
            Some(Self { year, month, day })
        }

        pub fn succ_opt(&self) -> Option<Self> {
            let days = days_from_civil(self.year, self.month, self.day).checked_add(1)?;
            let (year, month, day) = civil_from_days(days);
            Some(Self { year, month, day })
        }
    }

    impl fmt::Display for NaiveDate {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub struct Duration {
        secs: i64,
        nanos: i32,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct OutOfRangeError;

    impl fmt::Display for OutOfRangeError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("duration is negative")
        }
    }

    impl std::error::Error for OutOfRangeError {}

    impl Duration {
        pub fn seconds(secs: i64) -> Self {
            Self { secs, nanos: 0 }
        }
        pub fn milliseconds(ms: i64) -> Self {
            Self {
                secs: ms.div_euclid(1000),
                nanos: (ms.rem_euclid(1000) * 1_000_000) as i32,
            }
        }
        pub fn num_seconds(&self) -> i64 {
            self.secs
        }
        pub fn num_milliseconds(&self) -> i64 {
            self.secs
                .saturating_mul(1000)
                .saturating_add(i64::from(self.nanos / 1_000_000))
        }
        pub fn to_std(&self) -> Result<std::time::Duration, OutOfRangeError> {
            if self.secs < 0 || self.nanos < 0 {
                return Err(OutOfRangeError);
            }
            Ok(std::time::Duration::new(
                self.secs as u64,
                self.nanos as u32,
            ))
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Utc;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Local;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct FixedOffset {
        offset_secs: i32,
    }

    impl FixedOffset {
        pub fn east_opt(secs: i32) -> Option<Self> {
            if (-86_399..=86_399).contains(&secs) {
                Some(Self { offset_secs: secs })
            } else {
                None
            }
        }
        pub fn local_minus_utc(&self) -> i32 {
            self.offset_secs
        }
    }

    #[derive(Clone, Copy, Debug)]
    pub enum LocalResult<T> {
        Single(T),
        None,
    }

    impl<T> LocalResult<T> {
        pub fn single(self) -> Option<T> {
            match self {
                Self::Single(v) => Some(v),
                Self::None => None,
            }
        }
    }

    pub trait TimeZone: Copy {
        fn offset_for_utc_secs(&self, utc_secs: i64) -> i32;

        fn timestamp_millis_opt(&self, millis: i64) -> LocalResult<DateTime<Self>> {
            let secs = millis.div_euclid(1000);
            let nanos = (millis.rem_euclid(1000) * 1_000_000) as u32;
            LocalResult::Single(DateTime {
                utc_secs: secs,
                nanos,
                offset_secs: self.offset_for_utc_secs(secs),
                _tz: PhantomData,
            })
        }
    }

    impl TimeZone for Utc {
        fn offset_for_utc_secs(&self, _utc_secs: i64) -> i32 {
            0
        }
    }

    impl TimeZone for FixedOffset {
        fn offset_for_utc_secs(&self, _utc_secs: i64) -> i32 {
            self.offset_secs
        }
    }

    impl TimeZone for Local {
        fn offset_for_utc_secs(&self, utc_secs: i64) -> i32 {
            local_offset_seconds_for(utc_secs)
        }
    }

    #[derive(Clone, Copy, Debug)]
    pub struct DateTime<Tz> {
        utc_secs: i64,
        nanos: u32,
        offset_secs: i32,
        _tz: PhantomData<Tz>,
    }

    impl<Tz1, Tz2> PartialEq<DateTime<Tz2>> for DateTime<Tz1> {
        fn eq(&self, other: &DateTime<Tz2>) -> bool {
            self.utc_secs == other.utc_secs && self.nanos == other.nanos
        }
    }
    impl<Tz> Eq for DateTime<Tz> {}

    impl<Tz1, Tz2> PartialOrd<DateTime<Tz2>> for DateTime<Tz1> {
        fn partial_cmp(&self, other: &DateTime<Tz2>) -> Option<Ordering> {
            Some(
                self.utc_secs
                    .cmp(&other.utc_secs)
                    .then_with(|| self.nanos.cmp(&other.nanos)),
            )
        }
    }
    impl<Tz> Ord for DateTime<Tz> {
        fn cmp(&self, other: &Self) -> Ordering {
            self.utc_secs
                .cmp(&other.utc_secs)
                .then_with(|| self.nanos.cmp(&other.nanos))
        }
    }

    impl Utc {
        pub fn now() -> DateTime<Utc> {
            DateTime::<Utc>::from(SystemTime::now())
        }
    }

    impl Local {
        pub fn now() -> DateTime<Local> {
            let utc = Utc::now();
            utc.with_timezone(&Local)
        }
    }

    impl From<SystemTime> for DateTime<Utc> {
        fn from(time: SystemTime) -> Self {
            let (utc_secs, nanos) = match time.duration_since(UNIX_EPOCH) {
                Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
                Err(e) => {
                    let d = e.duration();
                    let s = d.as_secs() as i64;
                    if d.subsec_nanos() == 0 {
                        (-s, 0)
                    } else {
                        (-s - 1, 1_000_000_000 - d.subsec_nanos())
                    }
                }
            };
            Self {
                utc_secs,
                nanos,
                offset_secs: 0,
                _tz: PhantomData,
            }
        }
    }

    impl<Tz> Add<Duration> for DateTime<Tz> {
        type Output = Self;
        fn add(self, rhs: Duration) -> Self::Output {
            let total_nanos = i64::from(self.nanos) + i64::from(rhs.nanos);
            let extra_secs = total_nanos.div_euclid(1_000_000_000);
            let nanos = total_nanos.rem_euclid(1_000_000_000) as u32;
            Self {
                utc_secs: self
                    .utc_secs
                    .saturating_add(rhs.secs)
                    .saturating_add(extra_secs),
                nanos,
                offset_secs: self.offset_secs,
                _tz: PhantomData,
            }
        }
    }

    impl<Tz1, Tz2> Sub<DateTime<Tz2>> for DateTime<Tz1> {
        type Output = Duration;
        fn sub(self, rhs: DateTime<Tz2>) -> Self::Output {
            let diff_nanos = i64::from(self.nanos) - i64::from(rhs.nanos);
            let carry = diff_nanos.div_euclid(1_000_000_000);
            let nanos = diff_nanos.rem_euclid(1_000_000_000) as i32;
            Duration {
                secs: self
                    .utc_secs
                    .saturating_sub(rhs.utc_secs)
                    .saturating_add(carry),
                nanos,
            }
        }
    }

    impl<Tz> DateTime<Tz> {
        pub fn timestamp(&self) -> i64 {
            self.utc_secs
        }

        pub fn timestamp_millis(&self) -> i64 {
            self.utc_secs
                .saturating_mul(1000)
                .saturating_add(i64::from(self.nanos / 1_000_000))
        }

        pub fn timestamp_subsec_nanos(&self) -> u32 {
            self.nanos
        }

        pub fn with_timezone<Tz2: TimeZone>(&self, tz: &Tz2) -> DateTime<Tz2> {
            DateTime {
                utc_secs: self.utc_secs,
                nanos: self.nanos,
                offset_secs: tz.offset_for_utc_secs(self.utc_secs),
                _tz: PhantomData,
            }
        }

        fn local_parts(&self) -> (i32, u32, u32, u32, u32, u32) {
            let local_secs = self.utc_secs.saturating_add(i64::from(self.offset_secs));
            let days = local_secs.div_euclid(86_400);
            let sec_of_day = local_secs.rem_euclid(86_400) as u32;
            let (y, m, d) = civil_from_days(days);
            (
                y,
                m,
                d,
                sec_of_day / 3600,
                (sec_of_day % 3600) / 60,
                sec_of_day % 60,
            )
        }

        pub fn date_naive(&self) -> NaiveDate {
            let (year, month, day, _, _, _) = self.local_parts();
            NaiveDate { year, month, day }
        }

        pub fn to_rfc3339(&self) -> String {
            self.to_rfc3339_opts(SecondsFormat::AutoSi, false)
        }

        pub fn to_rfc3339_opts(&self, secform: SecondsFormat, use_z: bool) -> String {
            let (y, m, d, hh, mm, ss) = self.local_parts();
            let mut out = format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}");
            match secform {
                SecondsFormat::Secs => {}
                SecondsFormat::Millis => {
                    let ms = self.nanos / 1_000_000;
                    out.push_str(&format!(".{ms:03}"));
                }
                SecondsFormat::Nanos => {
                    out.push_str(&format!(".{:09}", self.nanos));
                }
                SecondsFormat::AutoSi => {
                    if self.nanos != 0 {
                        out.push_str(&format!(".{:09}", self.nanos));
                    }
                }
            }
            if use_z && self.offset_secs == 0 {
                out.push('Z');
            } else {
                let sign = if self.offset_secs < 0 { '-' } else { '+' };
                let abs = self.offset_secs.unsigned_abs();
                out.push_str(&format!("{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60));
            }
            out
        }

        pub fn to_rfc2822(&self) -> String {
            const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
            const MONTHS: [&str; 12] = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ];
            let local_secs = self.utc_secs.saturating_add(i64::from(self.offset_secs));
            let days = local_secs.div_euclid(86_400);
            let wday = (days + 4).rem_euclid(7) as usize;
            let (y, m, d, hh, mm, ss) = self.local_parts();
            let sign = if self.offset_secs < 0 { '-' } else { '+' };
            let abs = self.offset_secs.unsigned_abs();
            format!(
                "{}, {:02} {} {:04} {:02}:{:02}:{:02} {}{:02}{:02}",
                DAYS[wday],
                d,
                MONTHS[(m as usize).saturating_sub(1).min(11)],
                y,
                hh,
                mm,
                ss,
                sign,
                abs / 3600,
                (abs % 3600) / 60
            )
        }

        pub fn format(&self, fmt_str: &str) -> String {
            let (y, m, d, hh, mm, ss) = self.local_parts();
            match fmt_str {
                "%Y-%m-%d %H:%M:%S" => format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}"),
                "%Y-%m-%d %H:%M:%S%.3f" => {
                    format!(
                        "{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}.{:03}",
                        self.nanos / 1_000_000
                    )
                }
                _ => {
                    let sign = if self.offset_secs < 0 { '-' } else { '+' };
                    let abs = self.offset_secs.unsigned_abs();
                    fmt_str
                        .replace("%Y", &format!("{y:04}"))
                        .replace("%m", &format!("{m:02}"))
                        .replace("%d", &format!("{d:02}"))
                        .replace("%H", &format!("{hh:02}"))
                        .replace("%M", &format!("{mm:02}"))
                        .replace("%S", &format!("{ss:02}"))
                        .replace("%.3f", &format!(".{:03}", self.nanos / 1_000_000))
                        .replace(
                            "%:z",
                            &format!("{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60),
                        )
                }
            }
        }
    }

    impl DateTime<Utc> {
        pub fn from_timestamp(secs: i64, nsecs: u32) -> Option<Self> {
            if nsecs >= 1_000_000_000 {
                return None;
            }
            Some(Self {
                utc_secs: secs,
                nanos: nsecs,
                offset_secs: 0,
                _tz: PhantomData,
            })
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ParseError(String);

    impl fmt::Display for ParseError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for ParseError {}

    impl DateTime<FixedOffset> {
        pub fn parse_from_rfc3339(input: &str) -> Result<Self, ParseError> {
            let b = input.as_bytes();
            if b.len() < 20
                || b[4] != b'-'
                || b[7] != b'-'
                || !matches!(b[10], b'T' | b't' | b' ')
                || b[13] != b':'
                || b[16] != b':'
            {
                return Err(ParseError(format!("invalid rfc3339: {input}")));
            }
            let year: i32 = input[0..4]
                .parse()
                .map_err(|_| ParseError("bad year".into()))?;
            let month: u32 = input[5..7]
                .parse()
                .map_err(|_| ParseError("bad month".into()))?;
            let day: u32 = input[8..10]
                .parse()
                .map_err(|_| ParseError("bad day".into()))?;
            let hour: u32 = input[11..13]
                .parse()
                .map_err(|_| ParseError("bad hour".into()))?;
            let min: u32 = input[14..16]
                .parse()
                .map_err(|_| ParseError("bad min".into()))?;
            let sec: u32 = input[17..19]
                .parse()
                .map_err(|_| ParseError("bad sec".into()))?;
            if !(1..=12).contains(&month)
                || day == 0
                || day > days_in_month(year, month)
                || hour > 23
                || min > 59
                || sec > 60
            {
                return Err(ParseError(format!("out-of-range rfc3339: {input}")));
            }
            let mut pos = 19;
            let mut nanos = 0u32;
            if b.get(pos) == Some(&b'.') {
                pos += 1;
                let frac_start = pos;
                while b.get(pos).is_some_and(u8::is_ascii_digit) {
                    pos += 1;
                }
                let frac = &input[frac_start..pos];
                if frac.is_empty() {
                    return Err(ParseError("empty fractional seconds".into()));
                }
                let mut scale = 100_000_000u32;
                for ch in frac.bytes().take(9) {
                    nanos += u32::from(ch - b'0') * scale;
                    scale /= 10;
                }
            }
            let tz_part = &input[pos..];
            let offset_secs = parse_tz_offset(tz_part)?;
            let days = days_from_civil(year, month, day);
            let local_secs = days * 86_400
                + i64::from(hour) * 3_600
                + i64::from(min) * 60
                + i64::from(sec.min(59));
            Ok(Self {
                utc_secs: local_secs - i64::from(offset_secs),
                nanos,
                offset_secs,
                _tz: PhantomData,
            })
        }

        pub fn parse_from_str(input: &str, fmt: &str) -> Result<Self, ParseError> {
            if fmt == "%Y-%m-%d %H:%M:%S %:z" {
                // e.g. "2026-07-21 20:30:00 +08:00"
                let s = input.trim();
                let (dt_part, tz_part) = s
                    .rsplit_once(' ')
                    .ok_or_else(|| ParseError(format!("invalid datetime: {input}")))?;
                let normalized = format!("{}{}", dt_part.replace(' ', "T"), tz_part);
                return Self::parse_from_rfc3339(&normalized);
            }
            Self::parse_from_rfc3339(input)
        }

        pub fn parse_from_rfc2822(input: &str) -> Result<Self, ParseError> {
            let s = input.trim();
            let after_wday = match s.split_once(',') {
                Some((_, rest)) => rest.trim(),
                None => s,
            };
            let parts: Vec<&str> = after_wday.split_whitespace().collect();
            if parts.len() < 4 {
                return Err(ParseError(format!("invalid rfc2822: {input}")));
            }
            let day: u32 = parts[0].parse().map_err(|_| ParseError("bad day".into()))?;
            let month = match parts[1].to_ascii_lowercase().as_str() {
                "jan" => 1,
                "feb" => 2,
                "mar" => 3,
                "apr" => 4,
                "may" => 5,
                "jun" => 6,
                "jul" => 7,
                "aug" => 8,
                "sep" => 9,
                "oct" => 10,
                "nov" => 11,
                "dec" => 12,
                _ => return Err(ParseError(format!("bad month: {}", parts[1]))),
            };
            let year: i32 = parts[2]
                .parse()
                .map_err(|_| ParseError("bad year".into()))?;
            let mut hms = parts[3].split(':');
            let hour: u32 = hms
                .next()
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| ParseError("bad hour".into()))?;
            let min: u32 = hms
                .next()
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| ParseError("bad min".into()))?;
            let sec: u32 = hms
                .next()
                .map(|v| v.parse().map_err(|_| ParseError("bad sec".into())))
                .transpose()?
                .unwrap_or(0);
            if day == 0 || day > days_in_month(year, month) || hour > 23 || min > 59 || sec > 60 {
                return Err(ParseError(format!("out-of-range rfc2822: {input}")));
            }
            let offset_secs = match parts.get(4).copied().unwrap_or("GMT") {
                "GMT" | "UTC" | "UT" | "Z" => 0,
                tz => parse_tz_offset(tz)?,
            };
            let days = days_from_civil(year, month, day);
            let local_secs = days * 86_400
                + i64::from(hour) * 3_600
                + i64::from(min) * 60
                + i64::from(sec.min(59));
            Ok(Self {
                utc_secs: local_secs - i64::from(offset_secs),
                nanos: 0,
                offset_secs,
                _tz: PhantomData,
            })
        }
    }

    fn parse_tz_offset(tz: &str) -> Result<i32, ParseError> {
        if matches!(tz, "Z" | "z") {
            return Ok(0);
        }
        let b = tz.as_bytes();
        let sign = match b.first() {
            Some(b'+') => 1,
            Some(b'-') => -1,
            _ => return Err(ParseError(format!("invalid timezone offset: {tz}"))),
        };
        let (hh, mm) = if b.len() == 6 && b[3] == b':' {
            (
                tz[1..3]
                    .parse::<i32>()
                    .map_err(|_| ParseError("bad tz hour".into()))?,
                tz[4..6]
                    .parse::<i32>()
                    .map_err(|_| ParseError("bad tz min".into()))?,
            )
        } else if b.len() == 5 {
            (
                tz[1..3]
                    .parse::<i32>()
                    .map_err(|_| ParseError("bad tz hour".into()))?,
                tz[3..5]
                    .parse::<i32>()
                    .map_err(|_| ParseError("bad tz min".into()))?,
            )
        } else {
            return Err(ParseError(format!("invalid timezone offset: {tz}")));
        };
        if !(0..=23).contains(&hh) || !(0..=59).contains(&mm) {
            return Err(ParseError(format!("out-of-range timezone offset: {tz}")));
        }
        Ok(sign * (hh * 3600 + mm * 60))
    }

    fn is_leap(year: i32) -> bool {
        (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
    }

    fn days_in_month(year: i32, month: u32) -> u32 {
        match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => {
                if is_leap(year) {
                    29
                } else {
                    28
                }
            }
            _ => 0,
        }
    }

    /// Howard Hinnant's `days_from_civil` (days since 1970-01-01).
    fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
        let y = i64::from(year) - i64::from(month <= 2);
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = (y - era * 400) as u64;
        let m = u64::from(month);
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe as i64 - 719_468
    }

    /// Howard Hinnant's `civil_from_days`.
    fn civil_from_days(days: i64) -> (i32, u32, u32) {
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = (z - era * 146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe as i64 + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
        let year = (y + i64::from(m <= 2)) as i32;
        (year, m, d)
    }

    fn local_offset_seconds_for(utc_secs: i64) -> i32 {
        #[cfg(unix)]
        {
            #[repr(C)]
            struct Tm {
                tm_sec: i32,
                tm_min: i32,
                tm_hour: i32,
                tm_mday: i32,
                tm_mon: i32,
                tm_year: i32,
                tm_wday: i32,
                tm_yday: i32,
                tm_isdst: i32,
                tm_gmtoff: isize,
                tm_zone: *const i8,
            }
            unsafe extern "C" {
                fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
            }
            let mut tm = std::mem::MaybeUninit::<Tm>::zeroed();
            let ptr = unsafe { localtime_r(&utc_secs, tm.as_mut_ptr()) };
            if !ptr.is_null() {
                return unsafe { tm.assume_init().tm_gmtoff as i32 };
            }
            0
        }
        #[cfg(windows)]
        {
            let _ = utc_secs;
            #[repr(C)]
            struct SysTime {
                w: [u16; 8],
            }
            #[repr(C)]
            struct TzInfo {
                bias: i32,
                standard_name: [u16; 32],
                standard_date: SysTime,
                standard_bias: i32,
                daylight_name: [u16; 32],
                daylight_date: SysTime,
                daylight_bias: i32,
            }
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetTimeZoneInformation(lp_tz: *mut TzInfo) -> u32;
            }
            let mut tz = std::mem::MaybeUninit::<TzInfo>::zeroed();
            let tz_id = unsafe { GetTimeZoneInformation(tz.as_mut_ptr()) };
            let tz = unsafe { tz.assume_init() };
            let total_bias_min = tz.bias
                + match tz_id {
                    1 => tz.standard_bias,
                    2 => tz.daylight_bias,
                    _ => 0,
                };
            -total_bias_min * 60
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = utc_secs;
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        use sha2::{Digest, Sha256};
        assert_eq!(
            format!("{:x}", Sha256::digest(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            format!("{:x}", Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let mut h = Sha256::new();
        h.update(b"abcdbcdecdefdefgefghfghighijhijk");
        h.update(b"ijkljklmklmnlmnomnopnopq");
        assert_eq!(
            format!("{:x}", h.finalize()),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn uuid_v4_roundtrips_and_validates() {
        let id = uuid::Uuid::new_v4();
        let text = id.to_string();
        assert_eq!(text.len(), 36);
        assert_eq!(uuid::Uuid::parse_str(&text).unwrap(), id);
        assert_eq!(uuid::Uuid::parse_str(&id.simple().to_string()).unwrap(), id);
        assert!(uuid::Uuid::parse_str("not-a-uuid").is_err());
    }

    #[test]
    fn semver_ordering_matches_spec() {
        use semver::Version;
        let v1 = Version::parse("1.2.3-alpha.2").unwrap();
        let v2 = Version::parse("1.2.3-alpha.10").unwrap();
        let v3 = Version::parse("1.2.3").unwrap();
        assert!(v1 < v2);
        assert!(v2 < v3);
        assert!(!v1.pre.is_empty());
        assert!(v3.pre.is_empty());
        assert!(Version::parse("01.2.3").is_err());
    }

    #[test]
    fn chrono_rfc3339_and_rfc2822_roundtrip() {
        let dt = chrono::DateTime::parse_from_rfc3339("2026-07-21T20:30:00+08:00").unwrap();
        assert_eq!(dt.format("%Y-%m-%d %H:%M:%S"), "2026-07-21 20:30:00");
        let utc = dt.with_timezone(&chrono::Utc);
        assert_eq!(
            utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "2026-07-21T12:30:00Z"
        );
        let rfc2822 = utc.to_rfc2822();
        let parsed = chrono::DateTime::parse_from_rfc2822(&rfc2822).unwrap();
        assert_eq!(parsed.timestamp(), utc.timestamp());
    }

    #[test]
    fn chrono_duration_to_std_rejects_negative() {
        assert_eq!(
            chrono::Duration::milliseconds(1_500).to_std(),
            Ok(std::time::Duration::from_millis(1_500))
        );
        assert_eq!(
            chrono::Duration::milliseconds(-1).to_std(),
            Err(chrono::OutOfRangeError)
        );
    }
}

//! AWS for the litellm facade: the SigV4 headers of a Bedrock request and the real credentials source
//! (`AwsChain`, through aws-config). The ONLY file of the facade that names `aws_config`,
//! `aws_credential_types` and `aws_sigv4`.
//!
//! litellm signs with botocore's SigV4Auth and finds keys with boto3 (`Session(profile_name=..)`,
//! `get_credentials()`, STS AssumeRole). aws-config walks the same chain; the profile names botocore
//! knows (and so its ProfileNotFound) are read here the way botocore reads the two files.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use aws_config::ecs::EcsCredentialsProvider;
use aws_config::imds::credentials::ImdsCredentialsProvider;
use aws_config::meta::credentials::CredentialsProviderChain;
use aws_config::meta::region::ProvideRegion;
use aws_config::profile::{ProfileFileCredentialsProvider, ProfileFileRegionProvider};
use aws_config::provider_config::ProviderConfig;
use aws_config::sts::AssumeRoleProvider;
use aws_config::web_identity_token::WebIdentityTokenCredentialsProvider;
use aws_config::{BehaviorVersion, Region};
use aws_credential_types::provider::error::CredentialsError;
use aws_credential_types::provider::ProvideCredentials;
use aws_credential_types::Credentials;
use aws_sigv4::http_request::{
    sign, PayloadChecksumKind, PercentEncodingMode, SessionTokenMode, SignableBody,
    SignableRequest, SignatureLocation, SigningSettings, UriPathNormalizationMode,
};
use aws_sigv4::sign::v4;

use super::{
    AwsCredentials, AwsFiles, CredentialsFailure, CredentialsKind, CredentialsQuery,
    CredentialsSource,
};

/// The name aws-config keeps with credentials made here (it is never sent).
const PROVIDER_NAME: &str = "litellm";

/// Credentials with an expiry are looked up again when less than this is left.
const REFRESH_BEFORE_EXPIRY: Duration = Duration::from_secs(5 * 60);

/// The headers botocore's SigV4Auth adds for service "bedrock": `x-amz-date`, `x-amz-security-token`
/// when there is a token, `authorization`. Signed: content-type (application/json), host, and these.
/// No `x-amz-content-sha256`; the canonical path is the sent path encoded once more, `//` collapsed.
pub(crate) fn sigv4_headers(
    credentials: &AwsCredentials,
    region: &str,
    now: SystemTime,
    url: &str,
    body: &[u8],
) -> Result<Vec<(String, String)>, String> {
    let mut settings = SigningSettings::default();
    settings.percent_encoding_mode = PercentEncodingMode::Double;
    settings.uri_path_normalization_mode = UriPathNormalizationMode::Enabled;
    settings.payload_checksum_kind = PayloadChecksumKind::NoHeader;
    settings.signature_location = SignatureLocation::Headers;
    settings.session_token_mode = SessionTokenMode::Include;
    let identity = to_aws(credentials).into();
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region(region)
        .name("bedrock")
        .time(now)
        .settings(settings)
        .build()
        .map_err(|e| error_text(&e))?
        .into();
    let headers = [("content-type", "application/json")];
    let request = SignableRequest::new("POST", url, headers.into_iter(), SignableBody::Bytes(body))
        .map_err(|e| error_text(&e))?;
    let (instructions, _signature) = sign(request, &params)
        .map_err(|e| error_text(&e))?
        .into_parts();
    Ok(instructions
        .headers()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect())
}

fn to_aws(credentials: &AwsCredentials) -> Credentials {
    Credentials::new(
        credentials.access_key_id.clone(),
        credentials.secret_access_key.clone(),
        credentials.session_token.clone(),
        None,
        PROVIDER_NAME,
    )
}

fn from_aws(credentials: &Credentials) -> AwsCredentials {
    AwsCredentials {
        access_key_id: credentials.access_key_id().to_string(),
        secret_access_key: credentials.secret_access_key().to_string(),
        session_token: credentials.session_token().map(str::to_string),
    }
}

/// An error's Display followed by the Display of each of its sources, joined with ": " (a source whose
/// text the one above already holds is left out).
fn error_text(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(inner) = source {
        let part = inner.to_string();
        if !part.is_empty() && !text.contains(&part) {
            text.push_str(": ");
            text.push_str(&part);
        }
        source = inner.source();
    }
    text
}

// ---- the profile names botocore knows

/// The profiles of the two files as botocore's `Session.full_config` finds them: in the config file a
/// section `profile <name>` (split as `shlex.split` does, two words) or `default`; in the credentials
/// file every section. A file that is not there adds nothing; one that cannot be parsed is botocore's
/// ConfigParseError.
fn botocore_profiles(files: &AwsFiles) -> Result<Vec<String>, CredentialsFailure> {
    let mut profiles = Vec::new();
    for section in raw_config_sections(&files.config)? {
        if section.starts_with("profile") {
            if let Some(name) = profile_section_name(&section) {
                profiles.push(name);
            }
        } else if section.starts_with("sso-session") || section.starts_with("services") {
            continue;
        } else if section == "default" {
            profiles.push(section);
        }
    }
    profiles.extend(raw_config_sections(&files.credentials)?);
    Ok(profiles)
}

/// botocore's ProfileNotFound when `name` is no profile of the files (also for "default": botocore
/// complains about any profile that was asked for by name).
fn check_profile(name: &str, files: &AwsFiles) -> Result<(), CredentialsFailure> {
    if botocore_profiles(files)?.iter().any(|p| p == name) {
        Ok(())
    } else {
        Err(CredentialsFailure::ProfileNotFound(name.to_string()))
    }
}

/// `_parse_section(key, values)`: the second word of `shlex.split(key)` when there are two.
fn profile_section_name(key: &str) -> Option<String> {
    match shlex_split(key) {
        Some(mut words) if words.len() == 2 => words.pop(),
        _ => None,
    }
}

/// `raw_config_parse(path)`: the section names of the file in order (`RawConfigParser()`, strict);
/// none when it is not a file; botocore's ConfigParseError when the parser fails, the text is not
/// UTF-8, or an indented block of a value holds a line with no `=`.
fn raw_config_sections(path: &Path) -> Result<Vec<String>, CredentialsFailure> {
    let parse_error = || {
        CredentialsFailure::Other(format!(
            "Unable to parse config file: {}",
            path.to_string_lossy()
        ))
    };
    if !crate::py::env::absolute(path).is_file() {
        return Ok(Vec::new());
    }
    // `cp.read([path])` skips a file it cannot open.
    let Ok(bytes) = crate::py::fs::read_bytes(path) else {
        return Ok(Vec::new());
    };
    let text = String::from_utf8(bytes).map_err(|_| parse_error())?;
    let text = if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    };
    let mut parser = crate::py::configparser::RawConfigParser::new(true);
    parser.read_string(&text).map_err(|_| parse_error())?;
    let sections = parser.sections();
    for section in &sections {
        let items = parser.items(section).map_err(|_| parse_error())?;
        for (_, value) in items {
            if value.starts_with('\n') && !nested_lines_ok(&value) {
                return Err(parse_error());
            }
        }
    }
    Ok(sections)
}

/// `_parse_nested(value)` succeeds: every line that is not blank holds a `=`.
fn nested_lines_ok(value: &str) -> bool {
    crate::py::text::splitlines(value, false)
        .into_iter()
        .map(crate::py::text::strip)
        .all(|line| line.is_empty() || line.contains('='))
}

/// `shlex.split(text)` (POSIX mode, no comments). None where Python raises ValueError (a quote that is
/// not closed, a backslash at the end).
fn shlex_split(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\r' | '\n' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\\' => {
                word.push(chars.next()?);
                in_word = true;
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        inner => word.push(inner),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => {
                            let next = chars.next()?;
                            if !matches!(next, '\\' | '"') {
                                word.push('\\');
                            }
                            word.push(next);
                        }
                        inner => word.push(inner),
                    }
                }
            }
            other => {
                word.push(other);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Some(words)
}

// ---- the real source

/// The two files for aws-config, and only these (not the ones of the process's own variables). A file
/// that is not there is left out: botocore reads it as empty, aws-config would fail on it.
#[allow(deprecated)] // the alias names the type of aws-runtime, a crate the program does not name
fn profile_files(files: &AwsFiles) -> aws_config::profile::profile_file::ProfileFiles {
    use aws_config::profile::profile_file::{ProfileFileKind, ProfileFiles};
    let mut builder = ProfileFiles::builder()
        .include_default_config_file(false)
        .include_default_credentials_file(false);
    let mut any = false;
    for (kind, path) in [
        (ProfileFileKind::Config, &files.config),
        (ProfileFileKind::Credentials, &files.credentials),
    ] {
        let path = crate::py::env::absolute(path);
        if path.is_file() {
            builder = builder.with_file(kind, path);
            any = true;
        }
    }
    if !any {
        // the set may not be empty: no file is an empty config
        builder = builder.with_contents(ProfileFileKind::Config, "");
    }
    builder.build()
}

/// What one provider said: credentials with their expiry, nothing (`not loaded`), or a failure.
type Found = Result<Option<(AwsCredentials, Option<SystemTime>)>, CredentialsFailure>;

fn found(result: Result<Credentials, CredentialsError>) -> Found {
    match result {
        Ok(credentials) => Ok(Some((from_aws(&credentials), credentials.expiry()))),
        Err(CredentialsError::CredentialsNotLoaded(_)) => Ok(None),
        Err(e) => Err(CredentialsFailure::Other(error_text(&e))),
    }
}

/// boto3's chain after the environment keys: the profile `profile` of the files, the web-identity
/// token file, the container role, the instance role (unless `imds_disabled`).
async fn default_chain(
    profile: &str,
    files: &AwsFiles,
    region: &str,
    imds_disabled: bool,
) -> Result<Credentials, CredentialsError> {
    let conf = ProviderConfig::default().with_region(Some(Region::new(region.to_string())));
    let profile_provider = ProfileFileCredentialsProvider::builder()
        .configure(&conf)
        .profile_files(profile_files(files))
        .profile_name(profile)
        .build();
    let mut chain = CredentialsProviderChain::first_try("Profile", profile_provider)
        .or_else(
            "WebIdentityToken",
            WebIdentityTokenCredentialsProvider::builder()
                .configure(&conf)
                .build(),
        )
        .or_else(
            "EcsContainer",
            EcsCredentialsProvider::builder().configure(&conf).build(),
        );
    if !imds_disabled {
        chain = chain.or_else(
            "Ec2InstanceMetadata",
            ImdsCredentialsProvider::builder().configure(&conf).build(),
        );
    }
    chain.provide_credentials().await
}

/// STS AssumeRole with the credentials of `base` (the default chain), as litellm's `_auth_with_aws_role`.
async fn assume_role(
    query: &CredentialsQuery,
    base: Credentials,
    role_arn: &str,
    session_name: &str,
    external_id: Option<&str>,
    sts_endpoint: Option<&str>,
) -> Result<Credentials, CredentialsError> {
    let region = Region::new(query.region.clone());
    let mut loader = aws_config::defaults(BehaviorVersion::latest())
        .region(region.clone())
        .profile_files(profile_files(&query.files))
        .profile_name(query.profile.as_deref().unwrap_or("default"))
        .credentials_provider(base);
    if let Some(endpoint) = sts_endpoint {
        loader = loader.endpoint_url(endpoint);
    }
    let sdk_config = loader.load().await;
    let mut builder = AssumeRoleProvider::builder(role_arn)
        .session_name(session_name)
        .region(region)
        .configure(&sdk_config);
    if let Some(id) = external_id {
        builder = builder.external_id(id);
    }
    builder.build().await.provide_credentials().await
}

/// One look-up of `query`, with no cache.
fn look_up(query: &CredentialsQuery) -> Found {
    let profile = query.profile.as_deref();
    match &query.kind {
        CredentialsKind::Profile { name } => check_profile(name, &query.files)?,
        CredentialsKind::DefaultChain | CredentialsKind::AssumeRole { .. } => {
            if let Some(name) = profile {
                check_profile(name, &query.files)?;
            }
        }
    }
    crate::rt::block_on(async {
        match &query.kind {
            CredentialsKind::Profile { name } => {
                let conf =
                    ProviderConfig::default().with_region(Some(Region::new(query.region.clone())));
                let provider = ProfileFileCredentialsProvider::builder()
                    .configure(&conf)
                    .profile_files(profile_files(&query.files))
                    .profile_name(name.as_str())
                    .build();
                found(provider.provide_credentials().await)
            }
            CredentialsKind::DefaultChain => found(
                default_chain(
                    profile.unwrap_or("default"),
                    &query.files,
                    &query.region,
                    query.imds_disabled,
                )
                .await,
            ),
            CredentialsKind::AssumeRole {
                role_arn,
                session_name,
                external_id,
                sts_endpoint,
            } => {
                let base = default_chain(
                    profile.unwrap_or("default"),
                    &query.files,
                    &query.region,
                    query.imds_disabled,
                )
                .await;
                let base = match base {
                    Ok(base) => base,
                    // botocore's NoCredentialsError, raised by the STS call
                    Err(CredentialsError::CredentialsNotLoaded(_)) => {
                        return Err(CredentialsFailure::Other(
                            "Unable to locate credentials".to_string(),
                        ))
                    }
                    Err(e) => return Err(CredentialsFailure::Other(error_text(&e))),
                };
                found(
                    assume_role(
                        query,
                        base,
                        role_arn,
                        session_name,
                        external_id.as_deref(),
                        sts_endpoint.as_deref(),
                    )
                    .await,
                )
            }
        }
    })
}

/// The real source: the AWS setup of this process through aws-config. Remembers what it found.
pub struct AwsChain {
    /// What was found per question, with its expiry (None: kept for the process).
    cache: Mutex<HashMap<CredentialsQuery, (AwsCredentials, Option<SystemTime>)>>,
}

impl AwsChain {
    pub fn new() -> AwsChain {
        AwsChain {
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn cached(&self, query: &CredentialsQuery) -> Option<AwsCredentials> {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let (credentials, expiry) = cache.get(query)?;
        match expiry {
            None => Some(credentials.clone()),
            Some(expiry) => match expiry.duration_since(SystemTime::now()) {
                Ok(left) if left > REFRESH_BEFORE_EXPIRY => Some(credentials.clone()),
                _ => None,
            },
        }
    }
}

impl Default for AwsChain {
    fn default() -> Self {
        AwsChain::new()
    }
}

impl CredentialsSource for AwsChain {
    fn credentials(
        &self,
        query: &CredentialsQuery,
    ) -> Result<Option<AwsCredentials>, CredentialsFailure> {
        if let Some(credentials) = self.cached(query) {
            return Ok(Some(credentials));
        }
        let Some((credentials, expiry)) = look_up(query)? else {
            return Ok(None);
        };
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(query.clone(), (credentials.clone(), expiry));
        Ok(Some(credentials))
    }

    fn profile_region(&self, profile: Option<&str>, files: &AwsFiles) -> Option<String> {
        let provider = ProfileFileRegionProvider::builder()
            .profile_files(profile_files(files))
            .profile_name(profile.unwrap_or("default"))
            .build();
        crate::rt::block_on(provider.region()).map(|region| region.as_ref().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::json::{dumps, DumpOptions};
    use serde_json::json;
    use std::path::PathBuf;

    /// p06 "non-ascii, quotes, newlines, control chars, trailing spaces": the body litellm sent.
    const NON_ASCII_CONVERSE_BODY: &str = "{\"messages\": [{\"role\": \"user\", \"content\": [{\"text\": \"Ti\\u1ebfng Vi\\u1ec7t \\\"q\\\" 'a' \\\\ /\\n\\ttab \\u0001\\u007f \\u00e9 \\u65e5\\u672c \\ud83d\\ude00 </script>  \"}]}], \"inferenceConfig\": {\"maxTokens\": 32768}, \"system\": [{\"text\": \"sys\\r\\n \"}]}";

    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";

    fn keys(token: Option<&str>) -> AwsCredentials {
        AwsCredentials {
            access_key_id: "AKIDEXAMPLE".to_string(),
            secret_access_key: SECRET.to_string(),
            session_token: token.map(str::to_string),
        }
    }

    fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
        headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn sigv4_signatures_of_the_probes() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_735_787_045); // 2025-01-02T03:04:05Z
        let small = dumps(
            &json!({
                "messages": [{"role": "user", "content": [{"text": "p"}]}],
                "inferenceConfig": {"maxTokens": 1},
            }),
            &DumpOptions::default(),
        );
        let converse = "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse";

        // p06 "non-ascii, quotes, newlines, control chars, trailing spaces"
        let h = sigv4_headers(
            &keys(None),
            "us-east-1",
            now,
            converse,
            NON_ASCII_CONVERSE_BODY.as_bytes(),
        )
        .expect("signed");
        assert_eq!(header(&h, "authorization"), Some("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=3d183748277889ae3497182f3f49d0155a01edf3872f77e8873bc1c566954347"));
        assert_eq!(header(&h, "x-amz-date"), Some("20250102T030405Z"));
        assert_eq!(header(&h, "x-amz-content-sha256"), None);
        assert_eq!(header(&h, "x-amz-security-token"), None);

        // p08 "session token"
        let h = sigv4_headers(
            &keys(Some("FwoGZXIvYXdzEXAMPLETOKEN==")),
            "us-east-1",
            now,
            converse,
            small.as_bytes(),
        )
        .expect("signed");
        assert_eq!(header(&h, "authorization"), Some("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-security-token, Signature=0fd03f20fe134bf26204e4b4300cf1d05adc249722ac2fe44b372231d21ee7df"));
        assert_eq!(
            header(&h, "x-amz-security-token"),
            Some("FwoGZXIvYXdzEXAMPLETOKEN==")
        );

        // p08 "AWS_BEDROCK_RUNTIME_ENDPOINT with a path and a trailing slash": a port, "//" in the path
        let local = "http://localhost:4566/bedrock//model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse";
        let h =
            sigv4_headers(&keys(None), "us-east-1", now, local, small.as_bytes()).expect("signed");
        assert_eq!(header(&h, "authorization"), Some("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=b2e85459db46759a7ba1e3f38beb19bdefe2e6e62da2bd210ec3fdf3a3cc44aa"));

        // InvokeModel: the id in the path as it is, with its ":"
        let invoke = "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-new-9-v1:0/invoke";
        let body = dumps(
            &json!({
                "messages": [{"role": "user", "content": [{"type": "text", "text": "Group these."}]}],
                "max_tokens": 32768,
                "system": [{"type": "text", "text": "sys"}],
                "anthropic_version": "bedrock-2023-05-31",
            }),
            &DumpOptions::default(),
        );
        let h =
            sigv4_headers(&keys(None), "us-east-1", now, invoke, body.as_bytes()).expect("signed");
        assert_eq!(header(&h, "authorization"), Some("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250102/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=bb881ad2eaa91134b9f1cb536013f2f5aea9b27f052772255b8f03f1b9b6d083"));
    }

    /// A temp folder that is removed when the test ends.
    struct Folder(PathBuf);
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = crate::py::fs::rmtree(&self.0, true);
        }
    }

    fn folder_with(credentials: Option<&str>, config: Option<&str>) -> (Folder, AwsFiles) {
        let folder = Folder(crate::py::fs::mkdtemp("litellm-aws-").expect("a temp folder"));
        let files = AwsFiles {
            credentials: folder.0.join("credentials"),
            config: folder.0.join("config"),
        };
        if let Some(text) = credentials {
            crate::py::fs::write_text(&files.credentials, text).expect("the credentials file");
        }
        if let Some(text) = config {
            crate::py::fs::write_text(&files.config, text).expect("the config file");
        }
        (folder, files)
    }

    fn query(kind: CredentialsKind, profile: Option<&str>, files: &AwsFiles) -> CredentialsQuery {
        CredentialsQuery {
            kind,
            profile: profile.map(str::to_string),
            files: files.clone(),
            region: "us-east-1".to_string(),
            imds_disabled: true,
        }
    }

    const CREDENTIALS: &str = "[default]\naws_access_key_id = AKIDDEFAULTFILE\naws_secret_access_key = secretdefault\n\n[work]\naws_access_key_id = AKIDWORKFILE\naws_secret_access_key = secretwork\naws_session_token = worktoken\n";
    const CONFIG: &str = "[default]\nregion = eu-central-1\n\n[profile work]\nregion = ap-northeast-1\n\n[profile cfg]\nregion = sa-east-1\naws_access_key_id = AKIDCONFIG\naws_secret_access_key = secretconfig\n";

    #[test]
    fn profile_files_give_credentials_and_region() {
        let (_folder, files) = folder_with(Some(CREDENTIALS), Some(CONFIG));
        let chain = AwsChain::new();
        let work = AwsCredentials {
            access_key_id: "AKIDWORKFILE".to_string(),
            secret_access_key: "secretwork".to_string(),
            session_token: Some("worktoken".to_string()),
        };
        let default = AwsCredentials {
            access_key_id: "AKIDDEFAULTFILE".to_string(),
            secret_access_key: "secretdefault".to_string(),
            session_token: None,
        };

        // AWS_PROFILE_NAME=work
        let q = query(
            CredentialsKind::Profile {
                name: "work".to_string(),
            },
            None,
            &files,
        );
        assert_eq!(chain.credentials(&q), Ok(Some(work.clone())));
        // the default chain: AWS_PROFILE, else "default"
        let q = query(CredentialsKind::DefaultChain, None, &files);
        assert_eq!(chain.credentials(&q), Ok(Some(default.clone())));
        let q = query(CredentialsKind::DefaultChain, Some("work"), &files);
        assert_eq!(chain.credentials(&q), Ok(Some(work.clone())));
        // keys in the config file
        let q = query(CredentialsKind::DefaultChain, Some("cfg"), &files);
        assert_eq!(
            chain.credentials(&q).map(|c| c.map(|c| c.access_key_id)),
            Ok(Some("AKIDCONFIG".to_string()))
        );

        // the region line of the profile in the config file
        assert_eq!(
            chain.profile_region(Some("work"), &files).as_deref(),
            Some("ap-northeast-1")
        );
        assert_eq!(
            chain.profile_region(None, &files).as_deref(),
            Some("eu-central-1")
        );
        assert_eq!(
            chain.profile_region(Some("cfg"), &files).as_deref(),
            Some("sa-east-1")
        );
        assert_eq!(chain.profile_region(Some("nope"), &files), None);

        // what was found is remembered: a change of the file is not seen by the same chain
        crate::py::fs::write_text(&files.credentials, "[default]\naws_access_key_id = AKIDNEW\naws_secret_access_key = new\n\n[work]\naws_access_key_id = AKIDNEW\naws_secret_access_key = new\n")
            .expect("the credentials file");
        let q = query(CredentialsKind::DefaultChain, None, &files);
        assert_eq!(chain.credentials(&q), Ok(Some(default)));
        assert_eq!(
            AwsChain::default()
                .credentials(&q)
                .map(|c| c.map(|c| c.access_key_id)),
            Ok(Some("AKIDNEW".to_string()))
        );
    }

    #[test]
    fn missing_profile_is_profile_not_found() {
        let (_folder, files) = folder_with(Some(CREDENTIALS), Some(CONFIG));
        let chain = AwsChain::new();
        let nope = Err(CredentialsFailure::ProfileNotFound("nope".to_string()));
        let q = query(
            CredentialsKind::Profile {
                name: "nope".to_string(),
            },
            None,
            &files,
        );
        assert_eq!(chain.credentials(&q), nope);
        let q = query(CredentialsKind::DefaultChain, Some("nope"), &files);
        assert_eq!(chain.credentials(&q), nope);

        // no files at all: botocore still complains about a profile asked for by name, "default" too
        let (_empty, none) = folder_with(None, None);
        let q = query(CredentialsKind::DefaultChain, Some("default"), &none);
        assert_eq!(
            chain.credentials(&q),
            Err(CredentialsFailure::ProfileNotFound("default".to_string()))
        );
        // a section of the config file without "profile " is no profile (but "default" is)
        let (_other, files) = folder_with(None, Some("[work]\nregion = us-east-1\n"));
        let q = query(
            CredentialsKind::Profile {
                name: "work".to_string(),
            },
            None,
            &files,
        );
        assert_eq!(
            chain.credentials(&q),
            Err(CredentialsFailure::ProfileNotFound("work".to_string()))
        );

        // a file botocore cannot parse
        let (_bad, files) = folder_with(Some("aws_access_key_id = x\n"), None);
        let q = query(CredentialsKind::DefaultChain, Some("work"), &files);
        assert_eq!(
            chain.credentials(&q),
            Err(CredentialsFailure::Other(format!(
                "Unable to parse config file: {}",
                files.credentials.to_string_lossy()
            )))
        );
    }

    #[test]
    fn nothing_found_is_none() {
        let chain = AwsChain::new();
        // no files
        let (_folder, files) = folder_with(None, None);
        let q = query(CredentialsKind::DefaultChain, None, &files);
        assert_eq!(chain.credentials(&q), Ok(None));
        assert_eq!(chain.profile_region(None, &files), None);
        // a profile with a region and no keys
        let (_other, files) = folder_with(None, Some("[default]\nregion = eu-west-1\n"));
        let q = query(CredentialsKind::DefaultChain, None, &files);
        assert_eq!(chain.credentials(&q), Ok(None));
        let q = query(CredentialsKind::DefaultChain, Some("default"), &files);
        assert_eq!(chain.credentials(&q), Ok(None));
        assert_eq!(
            chain.profile_region(None, &files).as_deref(),
            Some("eu-west-1")
        );
    }

    #[test]
    fn shlex_split_as_python() {
        assert_eq!(
            shlex_split("profile work"),
            Some(vec!["profile".to_string(), "work".to_string()])
        );
        assert_eq!(
            shlex_split("profile \"a b\""),
            Some(vec!["profile".to_string(), "a b".to_string()])
        );
        assert_eq!(
            shlex_split("profile 'it\\'"),
            Some(vec!["profile".to_string(), "it\\".to_string()])
        );
        assert_eq!(shlex_split("profile \"a"), None);
        assert_eq!(shlex_split("profile a\\"), None);
        assert_eq!(profile_section_name("profile"), None);
        assert_eq!(profile_section_name("profile a b"), None);
        assert_eq!(profile_section_name("profile  x "), Some("x".to_string()));
        assert_eq!(
            profile_section_name("profile \"with space\""),
            Some("with space".to_string())
        );
    }
}

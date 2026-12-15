//! `codewiki/cli/config_manager.py`: ~/.codewiki/config.json, and the API key in the system keyring
//! or, when no keyring is available, in ~/.codewiki/credentials.json.
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::deps::pykeyring;
use crate::docgen::config::validate_min_module_tokens;
use crate::interface::cli::models::config::{py_type_name, Configuration};
use crate::interface::cli::utils::errors::CodeWikiError;
use crate::interface::cli::utils::fs::{ensure_directory, safe_read, safe_write};
use crate::llm::backend::{is_caw_provider, is_google_provider, needs_api_key, needs_base_url};
use crate::llm::pricing::validate_pricing;
use crate::py;
use crate::py::exceptions::{AnyError, BuiltinError, OsError};
use crate::py::json::DumpOptions;
use crate::py::logging::Logger;
use crate::py::patch::Patch;

static LOGGER: Logger = Logger::new("codewiki.cli.config_manager");

pub const KEYRING_SERVICE: &str = "codewiki";
pub const KEYRING_API_KEY_ACCOUNT: &str = "api_key";
pub const CONFIG_VERSION: &str = "1.0";

pub static CONFIG_DIR: Patch<PathBuf> = Patch::new("codewiki.cli.config_manager.CONFIG_DIR");
pub static CONFIG_FILE: Patch<PathBuf> = Patch::new("codewiki.cli.config_manager.CONFIG_FILE");
pub static CREDENTIALS_FILE: Patch<PathBuf> =
    Patch::new("codewiki.cli.config_manager.CREDENTIALS_FILE");

/// `CONFIG_DIR`: `Path.home() / ".codewiki"`, unless a test set it.
pub fn config_dir() -> PathBuf {
    CONFIG_DIR
        .get()
        .unwrap_or_else(|| py::path::home().join(".codewiki"))
}

/// `CONFIG_FILE`: `Path.home() / ".codewiki" / "config.json"`, unless a test set it.
pub fn config_file() -> PathBuf {
    CONFIG_FILE
        .get()
        .unwrap_or_else(|| py::path::home().join(".codewiki").join("config.json"))
}

/// `CREDENTIALS_FILE`: `Path.home() / ".codewiki" / "credentials.json"`, unless a test set it.
pub fn credentials_file() -> PathBuf {
    CREDENTIALS_FILE
        .get()
        .unwrap_or_else(|| py::path::home().join(".codewiki").join("credentials.json"))
}

/// `path.exists()`, from the current folder of `py::env` for a relative path.
fn exists(path: &Path) -> bool {
    py::env::absolute(path).exists()
}

/// The keyword arguments of `ConfigManager.save(..)`; `None` leaves the saved value as it is.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SaveOptions {
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub main_model: Option<String>,
    pub cluster_model: Option<String>,
    pub fallback_model: Option<String>,
    pub default_output: Option<String>,
    pub max_tokens: Option<i64>,
    pub max_token_per_module: Option<i64>,
    pub max_token_per_leaf_module: Option<i64>,
    pub max_depth: Option<i64>,
    pub request_limit: Option<i64>,
    pub agent_retries: Option<i64>,
    pub provider: Option<String>,
    pub aws_region: Option<String>,
    pub api_version: Option<String>,
    pub azure_deployment: Option<String>,
    pub google_project: Option<String>,
    pub google_location: Option<String>,
    pub use_gitignore: Option<bool>,
    pub prompt_caching: Option<bool>,
    pub pricing: Option<Map<String, Value>>,
    pub min_token_per_module: Option<i64>,
}

/// `ConfigManager`: the configuration file, and the API key in the keyring or the credentials file.
pub struct ConfigManager {
    api_key: Option<String>,
    config: Option<Configuration>,
    force_no_keyring: bool,
    keyring_available: bool,
}

impl ConfigManager {
    /// `ConfigManager()`: reads CODEWIKI_NO_KEYRING and probes the keyring once.
    pub fn new() -> ConfigManager {
        let force_no_keyring = py::env::var("CODEWIKI_NO_KEYRING")
            .is_some_and(|value| matches!(py::text::strip(&value), "1" | "true" | "yes"));
        let mut manager = ConfigManager {
            api_key: None,
            config: None,
            force_no_keyring,
            keyring_available: false,
        };
        manager.keyring_available = manager.check_keyring_available();
        manager
    }

    /// `_check_keyring_available()`.
    fn check_keyring_available(&self) -> bool {
        if self.force_no_keyring {
            LOGGER.debug("Keyring disabled via CODEWIKI_NO_KEYRING");
            return false;
        }
        pykeyring::get_password(KEYRING_SERVICE, "__test__").is_ok()
    }

    /// `_load_api_key_from_file()`: None for a missing file, a file that cannot be read or holds no
    /// JSON, and for a missing or `null` key. A JSON text that is no object is Python's AttributeError;
    /// a key that is no string is refused.
    fn load_api_key_from_file(&self) -> Result<Option<String>, AnyError> {
        let path = credentials_file();
        if !exists(&path) {
            return Ok(None);
        }
        let content = match safe_read(&path) {
            Ok(content) => content,
            Err(CodeWikiError::FileSystem(_)) => return Ok(None),
            Err(other) => return Err(other.into()),
        };
        let Ok(data) = py::json::loads(&content) else {
            return Ok(None);
        };
        let Value::Object(data) = data else {
            return Err(BuiltinError::AttributeError(format!(
                "'{}' object has no attribute 'get'",
                py_type_name(&data)
            ))
            .into());
        };
        match data.get("api_key") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(key)) => Ok(Some(key.clone())),
            Some(other) => Err(CodeWikiError::Configuration(format!(
                "Invalid configuration value for 'api_key': expected str, got {}",
                py_type_name(other)
            ))
            .into()),
        }
    }

    /// `_save_api_key_to_file(api_key)`: credentials.json (plaintext), mode 0o600.
    fn save_api_key_to_file(&self, api_key: &str) -> Result<(), CodeWikiError> {
        ensure_directory(&config_dir(), 0o700)?;
        let mut data = Map::new();
        data.insert("api_key".to_string(), Value::String(api_key.to_string()));
        let path = credentials_file();
        safe_write(
            &path,
            &py::json::dumps(&Value::Object(data), &DumpOptions::indent(2)),
        )?;
        // Owner read/write only; an OSError is ignored.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                py::env::absolute(&path),
                std::fs::Permissions::from_mode(0o600),
            );
        }
        Ok(())
    }

    /// The keyring's key: `Ok(value)` of `get_password` (also None), `None` when the keyring failed.
    fn keyring_api_key(&self) -> Option<Option<String>> {
        pykeyring::get_password(KEYRING_SERVICE, KEYRING_API_KEY_ACCOUNT).ok()
    }

    /// `load()`: false when there is no config file; true after the file and the key were read.
    pub fn load(&mut self) -> Result<bool, AnyError> {
        let path = config_file();
        if !exists(&path) {
            return Ok(false);
        }

        let content = match safe_read(&path) {
            Ok(content) => content,
            Err(CodeWikiError::FileSystem(message)) => {
                return Err(CodeWikiError::Configuration(format!(
                    "Failed to load configuration: {message}"
                ))
                .into())
            }
            Err(other) => return Err(other.into()),
        };
        let data = py::json::loads(&content).map_err(|e| {
            AnyError::from(CodeWikiError::Configuration(format!(
                "Failed to load configuration: {e}"
            )))
        })?;
        let Value::Object(data) = data else {
            return Err(BuiltinError::AttributeError(format!(
                "'{}' object has no attribute 'get'",
                py_type_name(&data)
            ))
            .into());
        };

        // The version is not checked (the source leaves a place for a migration).
        self.config = Some(Configuration::from_dict(&data)?);

        if self.keyring_available {
            if let Some(key) = self.keyring_api_key() {
                self.api_key = key;
            }
        }
        if self.api_key.is_none() {
            self.api_key = self.load_api_key_from_file()?;
        }
        Ok(true)
    }

    /// `save(**kwargs)`: sets the given fields, validates when enough is set, stores the key and
    /// writes config.json.
    pub fn save(&mut self, options: SaveOptions) -> Result<(), AnyError> {
        match ensure_directory(&config_dir(), 0o700) {
            Ok(_) => {}
            Err(CodeWikiError::FileSystem(message)) => {
                return Err(CodeWikiError::Configuration(format!(
                    "Cannot create config directory: {message}"
                ))
                .into())
            }
            Err(other) => return Err(other.into()),
        }

        // Load the existing configuration or start a new one.
        if self.config.is_none() {
            if exists(&config_file()) {
                self.load()?;
            } else {
                self.config = Some(Configuration::new("", "", ""));
            }
        }
        let Some(config) = self.config.as_mut() else {
            // The file went away between the two looks: Python fails on `None.provider`.
            return Err(BuiltinError::AttributeError(
                "'NoneType' object has no attribute 'provider'".to_string(),
            )
            .into());
        };

        let was_google = is_google_provider(&config.provider);
        let SaveOptions {
            api_key,
            base_url,
            main_model,
            cluster_model,
            fallback_model,
            default_output,
            max_tokens,
            max_token_per_module,
            max_token_per_leaf_module,
            max_depth,
            request_limit,
            agent_retries,
            provider,
            aws_region,
            api_version,
            azure_deployment,
            google_project,
            google_location,
            use_gitignore,
            prompt_caching,
            pricing,
            min_token_per_module,
        } = options;
        let fallback_given = fallback_model.is_some();

        if let Some(pricing) = pricing {
            validate_pricing(&Value::Object(pricing.clone()))
                .map_err(|exc| AnyError::from(CodeWikiError::Configuration(exc.to_string())))?;
            config.pricing = pricing;
        }
        if let Some(value) = base_url {
            config.base_url = value;
        }
        if let Some(value) = main_model {
            config.main_model = value;
        }
        if let Some(value) = cluster_model {
            config.cluster_model = value;
        }
        if let Some(value) = fallback_model {
            config.fallback_model = value;
        }
        if let Some(value) = default_output {
            config.default_output = value;
        }
        if let Some(value) = max_tokens {
            config.max_tokens = value;
        }
        if let Some(value) = min_token_per_module {
            validate_min_module_tokens(value)
                .map_err(|exc| AnyError::from(CodeWikiError::Configuration(exc.to_string())))?;
            config.min_token_per_module = value;
        }
        if let Some(value) = max_token_per_module {
            config.max_token_per_module = value;
        }
        if let Some(value) = max_token_per_leaf_module {
            config.max_token_per_leaf_module = value;
        }
        if let Some(value) = max_depth {
            config.max_depth = value;
        }
        if let Some(value) = request_limit {
            config.request_limit = value;
        }
        if let Some(value) = agent_retries {
            config.agent_retries = value;
        }
        if let Some(value) = provider {
            config.provider = value;
        }
        if let Some(value) = aws_region {
            config.aws_region = value;
        }
        if let Some(value) = api_version {
            config.api_version = value;
        }
        if let Some(value) = azure_deployment {
            config.azure_deployment = value;
        }
        if let Some(value) = google_project {
            config.google_project = value;
        }
        if let Some(value) = google_location {
            config.google_location = value;
        }
        if let Some(value) = use_gitignore {
            config.use_gitignore = value;
        }
        if let Some(value) = prompt_caching {
            config.prompt_caching = value;
        }

        // The glm-4p5 default fallback does not exist on Google endpoints; leaving Google, the Gemini
        // fallback set here would fail on the new endpoint.
        if is_google_provider(&config.provider)
            && !config.main_model.is_empty()
            && (config.fallback_model.is_empty() || config.fallback_model == "glm-4p5")
        {
            config.fallback_model = config.main_model.clone();
        } else if was_google && !is_google_provider(&config.provider) && !fallback_given {
            config.fallback_model = "glm-4p5".to_string();
        }

        // Validate whenever the minimum required fields are set.
        if is_caw_provider(&config.provider) {
            if !config.main_model.is_empty() {
                config.validate()?;
            }
        } else if (!config.base_url.is_empty() || !needs_base_url(&config.provider))
            && !config.main_model.is_empty()
            && !config.cluster_model.is_empty()
        {
            config.validate()?;
        }

        // The API key: keyring, falling back to the credentials file.
        if let Some(key) = api_key {
            self.api_key = Some(key.clone());
            if self.keyring_available {
                if pykeyring::set_password(KEYRING_SERVICE, KEYRING_API_KEY_ACCOUNT, &key).is_err()
                {
                    self.keyring_available = false;
                    self.save_api_key_to_file(&key)?;
                    LOGGER.warning(&format!(
                        "System keychain unavailable. API key stored in {} (plaintext). Set CODEWIKI_NO_KEYRING=1 to suppress this warning.",
                        py::path::to_text(&credentials_file())
                    ));
                }
            } else {
                self.save_api_key_to_file(&key)?;
            }
        }

        // The settings without the key go to config.json.
        let mut config_data = Map::new();
        config_data.insert(
            "version".to_string(),
            Value::String(CONFIG_VERSION.to_string()),
        );
        if let Some(config) = self.config.as_ref() {
            config_data.extend(config.to_dict());
        }
        let text = py::json::dumps(&Value::Object(config_data), &DumpOptions::indent(2));
        match safe_write(&config_file(), &text) {
            Ok(()) => Ok(()),
            Err(CodeWikiError::FileSystem(message)) => Err(CodeWikiError::Configuration(format!(
                "Failed to save configuration: {message}"
            ))
            .into()),
            Err(other) => Err(other.into()),
        }
    }

    /// `get_api_key()`: the cached key, else the keyring's, else the credentials file's.
    pub fn get_api_key(&mut self) -> Option<String> {
        if self.api_key.is_none() {
            if self.keyring_available {
                if let Some(key) = self.keyring_api_key() {
                    self.api_key = key;
                }
            }
            if self.api_key.is_none() {
                self.api_key = self.load_api_key_from_file().ok().flatten();
            }
        }
        self.api_key.clone()
    }

    /// `get_config()`: None before a successful `load` / `save`.
    pub fn get_config(&self) -> Option<&Configuration> {
        self.config.as_ref()
    }

    /// The same configuration, to change in place.
    pub fn get_config_mut(&mut self) -> Option<&mut Configuration> {
        self.config.as_mut()
    }

    /// `is_configured()`: a configuration, the key when the provider needs one, and every field set.
    pub fn is_configured(&mut self) -> bool {
        let Some(provider) = self.config.as_ref().map(|c| c.provider.clone()) else {
            return false;
        };
        if needs_api_key(&provider) && self.get_api_key().is_none() {
            return false;
        }
        self.config.as_ref().is_some_and(Configuration::is_complete)
    }

    /// `delete_api_key()`: the keyring entry and credentials.json; every error is ignored.
    pub fn delete_api_key(&mut self) {
        if self.keyring_available {
            let _ = pykeyring::delete_password(KEYRING_SERVICE, KEYRING_API_KEY_ACCOUNT);
        }
        let path = credentials_file();
        if exists(&path) {
            let _ = std::fs::remove_file(py::env::absolute(&path));
        }
        self.api_key = None;
    }

    /// `clear()`: the key, then config.json (its OSError passes), then the cached state.
    pub fn clear(&mut self) -> Result<(), OsError> {
        self.delete_api_key();
        let path = config_file();
        if exists(&path) {
            std::fs::remove_file(py::env::absolute(&path))
                .map_err(|e| OsError::from_io(&e, Some(&path)))?;
        }
        self.config = None;
        self.api_key = None;
        Ok(())
    }

    /// The property `keyring_available`.
    pub fn keyring_available(&self) -> bool {
        self.keyring_available
    }

    /// The property `config_file_path`.
    pub fn config_file_path(&self) -> PathBuf {
        config_file()
    }
}

impl Default for ConfigManager {
    fn default() -> Self {
        ConfigManager::new()
    }
}

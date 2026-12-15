//! `pydantic_ai.models`: the Model trait, model settings, WrapperModel, FallbackModel, FunctionModel.

use std::rc::Rc;

use super::exceptions::ModelError;
use super::messages::{ModelMessage, ModelRequestPart, ModelResponse, ModelResponsePart};
use super::tools::ToolDefinition;
use super::usage::RequestUsage;
use super::LocalBoxFuture;

/// `pydantic_ai.models.Model`: anything that answers a conversation. Object safe: models are held as
/// `Rc<dyn Model>`.
pub trait Model {
    /// `model.model_name`: the name that is asked for.
    fn model_name(&self) -> String;
    /// `model.settings`: the model's own settings. A wrapper gives the wrapped model's.
    fn settings(&self) -> Option<ModelSettings> {
        None
    }
    /// `await model.request(messages, model_settings, model_request_parameters)`: ONE request.
    fn request<'a>(
        &'a self,
        messages: &'a [ModelMessage],
        model_settings: Option<&'a ModelSettings>,
        model_request_parameters: &'a ModelRequestParameters,
    ) -> LocalBoxFuture<'a, Result<ModelResponse, ModelError>>;
    /// `isinstance(model, X)`: `model.as_any().downcast_ref::<X>()`.
    fn as_any(&self) -> &dyn std::any::Any;
}

/// `ModelSettings` / `OpenAIChatModelSettings` / `GoogleModelSettings`: a dict in Python.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModelSettings {
    /// `max_tokens=N`.
    pub max_tokens: Option<i64>,
    /// Every other key the caller gave. Kept, never sent.
    pub extra: serde_json::Map<String, serde_json::Value>,
}
pub type OpenAIChatModelSettings = ModelSettings;
pub type GoogleModelSettings = ModelSettings;

impl ModelSettings {
    /// `Settings(max_tokens=n)`.
    pub fn max_tokens(n: i64) -> ModelSettings {
        ModelSettings {
            max_tokens: Some(n),
            extra: serde_json::Map::new(),
        }
    }
    /// One more key (`extra`).
    pub fn with(mut self, key: &str, value: impl Into<serde_json::Value>) -> ModelSettings {
        self.extra.insert(key.to_string(), value.into());
        self
    }
    /// `merge_model_settings(base, overrides)`.
    ///
    /// Python tests the dicts for truth (`if base and overrides: base | overrides`, else
    /// `base or overrides`), so empty settings count as not given: `merge(Some(empty), None)` is None,
    /// `merge(None, Some(empty))` is the empty settings.
    pub fn merge(
        base: Option<&ModelSettings>,
        overrides: Option<&ModelSettings>,
    ) -> Option<ModelSettings> {
        let base_given = base.filter(|b| b.is_truthy());
        let overrides_given = overrides.filter(|o| o.is_truthy());
        match (base_given, overrides_given) {
            (Some(b), Some(o)) => {
                let mut merged = b.clone();
                if o.max_tokens.is_some() {
                    merged.max_tokens = o.max_tokens;
                }
                for (key, value) in &o.extra {
                    merged.extra.insert(key.clone(), value.clone());
                }
                Some(merged)
            }
            (Some(b), None) => Some(b.clone()),
            (None, _) => overrides.cloned(),
        }
    }

    /// `bool(settings)`: the dict has a key.
    fn is_truthy(&self) -> bool {
        self.max_tokens.is_some() || !self.extra.is_empty()
    }
}

/// `ModelRequestParameters()`: the tools of a request. Default: no tools.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModelRequestParameters {
    pub function_tools: Vec<ToolDefinition>,
}

/// `WrapperModel(wrapped)`: forwards `model_name`, `settings` and `request` to another model.
pub struct WrapperModel {
    pub wrapped: Rc<dyn Model>,
}

impl WrapperModel {
    pub fn new(wrapped: Rc<dyn Model>) -> WrapperModel {
        WrapperModel { wrapped }
    }
}

impl Model for WrapperModel {
    fn model_name(&self) -> String {
        self.wrapped.model_name()
    }
    fn settings(&self) -> Option<ModelSettings> {
        self.wrapped.settings()
    }
    fn request<'a>(
        &'a self,
        messages: &'a [ModelMessage],
        model_settings: Option<&'a ModelSettings>,
        model_request_parameters: &'a ModelRequestParameters,
    ) -> LocalBoxFuture<'a, Result<ModelResponse, ModelError>> {
        self.wrapped
            .request(messages, model_settings, model_request_parameters)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// A class of `fallback_on`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FallbackOn {
    /// `ModelAPIError`: also ModelHTTPError.
    ModelAPIError,
    /// `UnexpectedModelBehavior`: also ContentFilterError.
    UnexpectedModelBehavior,
}

/// `FallbackModel(main, backup, fallback_on=(..))`.
pub struct FallbackModel {
    pub models: Vec<Rc<dyn Model>>,
    pub fallback_on: Vec<FallbackOn>,
}

impl FallbackModel {
    /// The library's default `fallback_on`: `[FallbackOn::ModelAPIError]`.
    pub fn new(models: Vec<Rc<dyn Model>>) -> FallbackModel {
        FallbackModel {
            models,
            fallback_on: vec![FallbackOn::ModelAPIError],
        }
    }
    pub fn with_fallback_on(mut self, fallback_on: Vec<FallbackOn>) -> FallbackModel {
        self.fallback_on = fallback_on;
        self
    }

    /// `_should_fallback(exc)`: the error is an instance of one of the `fallback_on` classes.
    fn should_fallback(&self, error: &ModelError) -> bool {
        self.fallback_on.iter().any(|class| match class {
            FallbackOn::ModelAPIError => error.is_model_api_error(),
            FallbackOn::UnexpectedModelBehavior => error.is_unexpected_model_behavior(),
        })
    }
}

impl Model for FallbackModel {
    /// `fallback:` + the names of the models joined with `,`.
    fn model_name(&self) -> String {
        let names: Vec<String> = self.models.iter().map(|m| m.model_name()).collect();
        format!("fallback:{}", names.join(","))
    }
    fn settings(&self) -> Option<ModelSettings> {
        None
    }
    /// Asks the models in order, starting with the first on every request. An error of a
    /// `fallback_on` class is kept and the next model is asked; any other error is returned at once.
    /// All failed: a FallbackExceptionGroup with the errors in order.
    fn request<'a>(
        &'a self,
        messages: &'a [ModelMessage],
        model_settings: Option<&'a ModelSettings>,
        model_request_parameters: &'a ModelRequestParameters,
    ) -> LocalBoxFuture<'a, Result<ModelResponse, ModelError>> {
        Box::pin(async move {
            let mut exceptions = Vec::new();
            for model in &self.models {
                match model
                    .request(messages, model_settings, model_request_parameters)
                    .await
                {
                    Ok(response) => return Ok(response),
                    Err(error) if self.should_fallback(&error) => exceptions.push(error),
                    Err(error) => return Err(error),
                }
            }
            Err(ModelError::FallbackExceptionGroup {
                message: "All models from FallbackModel failed".to_string(),
                exceptions,
            })
        })
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// `pydantic_ai.models.function.AgentInfo`: the second argument of a FunctionModel's function.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AgentInfo {
    pub function_tools: Vec<ToolDefinition>,
    pub model_settings: Option<ModelSettings>,
}

/// The function of a FunctionModel.
type ModelFunction = dyn Fn(&[ModelMessage], &AgentInfo) -> Result<ModelResponse, ModelError>;

/// `FunctionModel(function, model_name=..)`: the scripted model of the tests.
pub struct FunctionModel {
    function: Rc<ModelFunction>,
    model_name: String,
}

impl FunctionModel {
    /// The model name is `function:<lambda>:`.
    pub fn new(
        function: impl Fn(&[ModelMessage], &AgentInfo) -> Result<ModelResponse, ModelError> + 'static,
    ) -> FunctionModel {
        FunctionModel {
            function: Rc::new(function),
            model_name: "function:<lambda>:".to_string(),
        }
    }
    /// `FunctionModel(f, model_name="main")`. An empty name is not taken (`model_name or ...`).
    pub fn with_model_name(mut self, model_name: &str) -> FunctionModel {
        if !model_name.is_empty() {
            self.model_name = model_name.to_string();
        }
        self
    }
}

impl Model for FunctionModel {
    fn model_name(&self) -> String {
        self.model_name.clone()
    }
    fn settings(&self) -> Option<ModelSettings> {
        None
    }
    /// Calls the function with the conversation and the request's tools and settings; the answer
    /// gets the model's name, and an estimate of the usage when it has none.
    fn request<'a>(
        &'a self,
        messages: &'a [ModelMessage],
        model_settings: Option<&'a ModelSettings>,
        model_request_parameters: &'a ModelRequestParameters,
    ) -> LocalBoxFuture<'a, Result<ModelResponse, ModelError>> {
        Box::pin(async move {
            let agent_info = AgentInfo {
                function_tools: model_request_parameters.function_tools.clone(),
                model_settings: ModelSettings::merge(self.settings().as_ref(), model_settings),
            };
            let mut response = (self.function)(messages, &agent_info)?;
            response.model_name = Some(self.model_name.clone());
            if !response.usage.has_values() {
                response.usage = estimate_usage(messages, &response);
            }
            Ok(response)
        })
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// `_estimate_usage(chain(messages, [response]))`: 50 tokens of overhead plus the words of every
/// prompt, tool return and retry text in; the words of the text and thinking parts, and one plus the
/// words of the arguments per tool call, out.
fn estimate_usage(messages: &[ModelMessage], response: &ModelResponse) -> RequestUsage {
    let mut request_tokens: u64 = 50;
    let mut response_tokens: u64 = 0;
    let responses = messages
        .iter()
        .filter_map(|m| match m {
            ModelMessage::Response(r) => Some(r),
            ModelMessage::Request(_) => None,
        })
        .chain(std::iter::once(response));
    for message in messages {
        if let ModelMessage::Request(request) = message {
            for part in &request.parts {
                request_tokens += match part {
                    ModelRequestPart::SystemPrompt(p) => estimate_string_tokens(&p.content),
                    ModelRequestPart::UserPrompt(p) => estimate_string_tokens(&p.content),
                    ModelRequestPart::ToolReturn(p) => {
                        estimate_string_tokens(&p.model_response_str())
                    }
                    ModelRequestPart::RetryPrompt(p) => estimate_string_tokens(&p.model_response()),
                };
            }
        }
    }
    for answer in responses {
        for part in &answer.parts {
            response_tokens += match part {
                ModelResponsePart::Text(p) => estimate_string_tokens(&p.content),
                ModelResponsePart::Thinking(p) => estimate_string_tokens(&p.content),
                ModelResponsePart::ToolCall(p) => 1 + estimate_string_tokens(&p.args_as_json_str()),
            };
        }
    }
    RequestUsage {
        input_tokens: request_tokens,
        output_tokens: response_tokens,
        ..RequestUsage::default()
    }
}

/// `_estimate_string_tokens(text)`: 0 for an empty text, else the number of pieces of
/// `re.split(r'[\s",.:]+', text.strip())` (empty pieces at the ends count too).
fn estimate_string_tokens(content: &str) -> u64 {
    if content.is_empty() {
        return 0;
    }
    let is_separator = |c: char| crate::py::text::is_space(c) || matches!(c, '"' | ',' | '.' | ':');
    let mut pieces: u64 = 1;
    let mut in_separator = false;
    for c in crate::py::text::strip(content).chars() {
        if is_separator(c) {
            if !in_separator {
                pieces += 1;
                in_separator = true;
            }
        } else {
            in_separator = false;
        }
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::pydantic_ai::{
        ModelRequest, RetryContent, RetryPromptPart, SystemPromptPart, TextPart, ThinkingPart,
        ToolCallArgs, ToolCallPart, ToolReturnPart, UserPromptPart,
    };
    use crate::py::exceptions::{BuiltinError, PyException};
    use std::cell::{Cell, RefCell};

    fn tool_def(name: &str) -> ToolDefinition {
        ToolDefinition {
            name: name.to_string(),
            description: None,
            parameters_json_schema: serde_json::json!({"additionalProperties": false, "properties": {}, "type": "object"}),
            strict: None,
        }
    }

    fn first_request() -> Vec<ModelMessage> {
        vec![ModelRequest::new(vec![
            ModelRequestPart::SystemPrompt(SystemPromptPart::new("You write documentation.")),
            ModelRequestPart::UserPrompt(UserPromptPart::new("hi")),
        ])
        .into()]
    }

    #[test]
    fn test_model_settings_merge() {
        let some = ModelSettings::max_tokens(1).with("a", 1);
        assert_eq!(some.max_tokens, Some(1));
        assert_eq!(some.extra.get("a"), Some(&serde_json::json!(1)));
        let over = ModelSettings::default().with("b", 2).with("a", 3);
        let merged = ModelSettings::merge(Some(&some), Some(&over)).unwrap();
        // {'max_tokens': 1, 'a': 3, 'b': 2}
        assert_eq!(merged.max_tokens, Some(1));
        let keys: Vec<&String> = merged.extra.keys().collect();
        assert_eq!(keys, vec!["a", "b"]);
        assert_eq!(merged.extra["a"], serde_json::json!(3));
        // the overrides' max_tokens wins when given
        let merged =
            ModelSettings::merge(Some(&some), Some(&ModelSettings::max_tokens(9))).unwrap();
        assert_eq!(merged.max_tokens, Some(9));
        assert_eq!(merged.extra["a"], serde_json::json!(1));
        // truth tests of the library: merge({}, None) is None, merge(None, {}) and merge({}, {}) are {}
        let empty = ModelSettings::default();
        assert_eq!(ModelSettings::merge(Some(&empty), None), None);
        assert_eq!(
            ModelSettings::merge(None, Some(&empty)),
            Some(empty.clone())
        );
        assert_eq!(
            ModelSettings::merge(Some(&empty), Some(&empty)),
            Some(empty.clone())
        );
        assert_eq!(ModelSettings::merge(None, None), None);
        // merge({'max_tokens': 1}, {}) is the base
        let base = ModelSettings::max_tokens(1);
        assert_eq!(
            ModelSettings::merge(Some(&base), Some(&empty)),
            Some(base.clone())
        );
        assert_eq!(
            ModelSettings::merge(Some(&empty), Some(&base)),
            Some(base.clone())
        );
    }

    /// A model with settings of its own, that records the settings of each request.
    struct SettingsModel {
        own: ModelSettings,
        seen: RefCell<Vec<Option<ModelSettings>>>,
    }
    impl Model for SettingsModel {
        fn model_name(&self) -> String {
            "inner".to_string()
        }
        fn settings(&self) -> Option<ModelSettings> {
            Some(self.own.clone())
        }
        fn request<'a>(
            &'a self,
            messages: &'a [ModelMessage],
            model_settings: Option<&'a ModelSettings>,
            _model_request_parameters: &'a ModelRequestParameters,
        ) -> LocalBoxFuture<'a, Result<ModelResponse, ModelError>> {
            Box::pin(async move {
                self.seen.borrow_mut().push(model_settings.cloned());
                let mut r = ModelResponse::new(vec![TextPart::new(&format!(
                    "{} messages",
                    messages.len()
                ))
                .into()]);
                r.model_name = Some("inner-v1".to_string());
                Ok(r)
            })
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    #[test]
    fn test_wrapper_model_forwards() {
        let inner = Rc::new(SettingsModel {
            own: ModelSettings::max_tokens(7),
            seen: RefCell::new(vec![]),
        });
        let wrapper = WrapperModel::new(inner.clone());
        assert_eq!(wrapper.model_name(), "inner");
        assert_eq!(wrapper.settings(), Some(ModelSettings::max_tokens(7)));
        assert!(wrapper.as_any().downcast_ref::<WrapperModel>().is_some());
        assert!(wrapper
            .wrapped
            .as_any()
            .downcast_ref::<SettingsModel>()
            .is_some());
        let given = ModelSettings::max_tokens(3);
        let response = crate::rt::block_on(wrapper.request(
            &first_request(),
            Some(&given),
            &ModelRequestParameters::default(),
        ))
        .unwrap();
        assert_eq!(response.text().as_deref(), Some("1 messages"));
        assert_eq!(response.model_name.as_deref(), Some("inner-v1"));
        assert_eq!(
            *inner.seen.borrow(),
            vec![Some(ModelSettings::max_tokens(3))]
        );
        // a wrapper of a FunctionModel: the name and the error pass through unchanged
        let f =
            FunctionModel::new(|_, _| Err(ModelError::http(503, "main", Some("failed".into()))))
                .with_model_name("main");
        let wrapper = WrapperModel::new(Rc::new(f));
        assert_eq!(wrapper.model_name(), "main");
        assert_eq!(wrapper.settings(), None);
        let err = crate::rt::block_on(wrapper.request(
            &first_request(),
            None,
            &ModelRequestParameters::default(),
        ))
        .unwrap_err();
        assert_eq!(err.class_name(), "ModelHTTPError");
        assert_eq!(
            err.to_string(),
            "status_code: 503, model_name: main, body: failed"
        );
    }

    // ---- probe fallback_wrapper.py: FallbackModel over two wrapped FunctionModels

    /// One request's behaviour of a scripted model: an error to raise, or the parts to answer.
    type Step = Rc<dyn Fn() -> Result<Vec<ModelResponsePart>, ModelError>>;

    fn ok() -> Step {
        Rc::new(|| Ok(vec![TextPart::new("ok").into()]))
    }
    fn tool() -> Step {
        Rc::new(|| {
            Ok(vec![ToolCallPart::with_id(
                "lookup",
                Some(ToolCallArgs::Dict(Default::default())),
                "t1",
            )
            .into()])
        })
    }
    fn http503() -> Step {
        Rc::new(|| Err(ModelError::http(503, "main", Some("failed".into()))))
    }
    fn unexpected(message: &'static str) -> Step {
        Rc::new(move || Err(ModelError::unexpected(message)))
    }
    fn connection() -> Step {
        Rc::new(|| Err(ModelError::api("main", "Connection error.")))
    }
    fn index_error() -> Step {
        Rc::new(|| {
            Err(ModelError::other(BuiltinError::IndexError(
                "list index out of range".into(),
            )))
        })
    }
    fn runtime(message: &'static str) -> Step {
        Rc::new(move || {
            Err(ModelError::other(BuiltinError::RuntimeError(
                message.into(),
            )))
        })
    }

    /// `model_of(name, behaviour)`: a FunctionModel that answers with the usage 100/20/40.
    fn model_of(name: &str, behaviour: Vec<Step>) -> Rc<dyn Model> {
        let n = Cell::new(0usize);
        let owner = name.to_string();
        let f = FunctionModel::new(move |_messages, _info| {
            let step = behaviour[n.get().min(behaviour.len() - 1)].clone();
            n.set(n.get() + 1);
            let parts = step()?;
            let mut r = ModelResponse::new(parts);
            r.model_name = Some(owner.clone());
            r.usage = RequestUsage {
                input_tokens: 100,
                output_tokens: 20,
                cache_read_tokens: 40,
                ..Default::default()
            };
            Ok(r)
        })
        .with_model_name(name);
        Rc::new(f)
    }

    /// The source's UsageModel: looks at each answer or error and passes it on.
    struct UsageModel {
        base: WrapperModel,
        requested: String,
        seen: Rc<RefCell<Vec<String>>>,
    }
    impl Model for UsageModel {
        fn model_name(&self) -> String {
            self.base.model_name()
        }
        fn settings(&self) -> Option<ModelSettings> {
            self.base.settings()
        }
        fn request<'a>(
            &'a self,
            messages: &'a [ModelMessage],
            model_settings: Option<&'a ModelSettings>,
            params: &'a ModelRequestParameters,
        ) -> LocalBoxFuture<'a, Result<ModelResponse, ModelError>> {
            Box::pin(async move {
                match self
                    .base
                    .wrapped
                    .request(messages, model_settings, params)
                    .await
                {
                    Err(e) => {
                        self.seen.borrow_mut().push(format!(
                            "{}: error {}",
                            self.requested,
                            e.class_name()
                        ));
                        Err(e)
                    }
                    Ok(r) => {
                        let tools: Vec<&str> = params
                            .function_tools
                            .iter()
                            .map(|t| t.name.as_str())
                            .collect();
                        self.seen.borrow_mut().push(format!(
                            "{}: model_name={} input_tokens={} n_messages={} settings={:?} tools={:?}",
                            self.requested,
                            r.model_name.as_deref().unwrap_or("None"),
                            r.usage.input_tokens,
                            messages.len(),
                            model_settings,
                            tools
                        ));
                        Ok(r)
                    }
                }
            })
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    struct Outcome {
        answered_by: Vec<String>,
        error: Option<ModelError>,
        seen: Vec<String>,
    }

    /// One `case(..)` of the probe: up to `requests` requests through the FallbackModel, as the
    /// agent makes them (the second one after the tool call `lookup` returned `found`).
    fn case(main: Vec<Step>, backup: Vec<Step>, fallback_on: Option<Vec<FallbackOn>>) -> Outcome {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let a = UsageModel {
            base: WrapperModel::new(model_of("main", main)),
            requested: "main".into(),
            seen: seen.clone(),
        };
        let b = UsageModel {
            base: WrapperModel::new(model_of("backup", backup)),
            requested: "backup".into(),
            seen: seen.clone(),
        };
        let mut model = FallbackModel::new(vec![Rc::new(a), Rc::new(b)]);
        if let Some(on) = fallback_on {
            model = model.with_fallback_on(on);
        }
        assert_eq!(model.model_name(), "fallback:main,backup");
        assert_eq!(model.settings(), None);
        let params = ModelRequestParameters {
            function_tools: vec![tool_def("lookup")],
        };
        let mut messages = first_request();
        let mut answered_by = Vec::new();
        let mut error = None;
        loop {
            match crate::rt::block_on(model.request(&messages, None, &params)) {
                Err(e) => {
                    error = Some(e);
                    break;
                }
                Ok(r) => {
                    answered_by.push(r.model_name.clone().unwrap_or_default());
                    let calls: Vec<String> = r
                        .tool_calls()
                        .iter()
                        .map(|c| c.tool_call_id.clone())
                        .collect();
                    messages.push(r.into());
                    if calls.is_empty() {
                        break;
                    }
                    let returns = calls
                        .iter()
                        .map(|id| {
                            ModelRequestPart::ToolReturn(ToolReturnPart::new("lookup", "found", id))
                        })
                        .collect();
                    messages.push(ModelRequest::new(returns).into());
                }
            }
        }
        let seen = seen.borrow().clone();
        Outcome {
            answered_by,
            error,
            seen,
        }
    }

    fn both() -> Option<Vec<FallbackOn>> {
        Some(vec![
            FallbackOn::ModelAPIError,
            FallbackOn::UnexpectedModelBehavior,
        ])
    }
    fn saw_ok(requested: &str, n_messages: usize) -> String {
        format!("{requested}: model_name={requested} input_tokens=100 n_messages={n_messages} settings=None tools=[\"lookup\"]")
    }
    fn saw_err(requested: &str, class: &str) -> String {
        format!("{requested}: error {class}")
    }

    #[test]
    fn test_fallback_model_matches_probe() {
        // main answers
        let o = case(vec![ok()], vec![ok()], both());
        assert!(o.error.is_none());
        assert_eq!(o.answered_by, vec!["main"]);
        assert_eq!(o.seen, vec![saw_ok("main", 1)]);
        // main fails with ModelHTTPError / UnexpectedModelBehavior / ModelAPIError (connection)
        for (step, class) in [
            (http503(), "ModelHTTPError"),
            (unexpected("Invalid response"), "UnexpectedModelBehavior"),
            (connection(), "ModelAPIError"),
        ] {
            let o = case(vec![step], vec![ok()], both());
            assert!(o.error.is_none());
            assert_eq!(o.answered_by, vec!["backup"]);
            assert_eq!(o.seen, vec![saw_err("main", class), saw_ok("backup", 1)]);
        }
        // both fail
        let o = case(vec![http503()], vec![unexpected("bad body")], both());
        let e = o.error.expect("both fail");
        assert_eq!(e.class_name(), "FallbackExceptionGroup");
        assert_eq!(
            e.to_string(),
            "All models from FallbackModel failed (2 sub-exceptions)"
        );
        assert_eq!(e.message(), "All models from FallbackModel failed");
        match &e {
            ModelError::FallbackExceptionGroup { exceptions, .. } => {
                let views: Vec<(String, String)> = exceptions
                    .iter()
                    .map(|x| (x.class_name().to_string(), x.to_string()))
                    .collect();
                assert_eq!(
                    views,
                    vec![
                        (
                            "ModelHTTPError".to_string(),
                            "status_code: 503, model_name: main, body: failed".to_string()
                        ),
                        (
                            "UnexpectedModelBehavior".to_string(),
                            "bad body".to_string()
                        ),
                    ]
                );
                assert_eq!(exceptions[0].status_code(), Some(503));
            }
            other => panic!("not a group: {other:?}"),
        }
        assert_eq!(
            o.seen,
            vec![
                saw_err("main", "ModelHTTPError"),
                saw_err("backup", "UnexpectedModelBehavior")
            ]
        );
        // default fallback_on: ModelHTTPError is covered
        let o = case(vec![http503()], vec![ok()], None);
        assert!(o.error.is_none());
        assert_eq!(o.answered_by, vec!["backup"]);
        assert_eq!(
            o.seen,
            vec![saw_err("main", "ModelHTTPError"), saw_ok("backup", 1)]
        );
        // every request starts again with the main model: main fails on the first request only
        let o = case(vec![http503(), ok()], vec![tool(), ok()], both());
        assert!(o.error.is_none());
        assert_eq!(o.answered_by, vec!["backup", "main"]);
        assert_eq!(
            o.seen,
            vec![
                saw_err("main", "ModelHTTPError"),
                saw_ok("backup", 1),
                saw_ok("main", 3)
            ]
        );
        // main fails on the second request only
        let o = case(vec![tool(), http503()], vec![ok()], both());
        assert!(o.error.is_none());
        assert_eq!(o.answered_by, vec!["main", "backup"]);
        assert_eq!(
            o.seen,
            vec![
                saw_ok("main", 1),
                saw_err("main", "ModelHTTPError"),
                saw_ok("backup", 3)
            ]
        );
        // one failure only: `(1 sub-exception)`
        let single = FallbackModel::new(vec![model_of("main", vec![http503()])]);
        assert_eq!(single.model_name(), "fallback:main");
        let e = crate::rt::block_on(single.request(
            &first_request(),
            None,
            &ModelRequestParameters::default(),
        ))
        .unwrap_err();
        assert_eq!(
            e.to_string(),
            "All models from FallbackModel failed (1 sub-exception)"
        );
        assert!(single.as_any().downcast_ref::<FallbackModel>().is_some());
    }

    #[test]
    fn test_fallback_passes_other_errors_at_once() {
        // main fails with an error not in fallback_on: IndexError, the backup is not asked
        let o = case(vec![index_error()], vec![ok()], both());
        let e = o.error.expect("IndexError");
        assert_eq!(e.class_name(), "IndexError");
        assert_eq!(e.to_string(), "list index out of range");
        assert!(o.answered_by.is_empty());
        assert_eq!(o.seen, vec![saw_err("main", "IndexError")]);
        // both fail, second with an error not in fallback_on: RuntimeError, not a group
        let o = case(vec![http503()], vec![runtime("boom")], both());
        let e = o.error.expect("RuntimeError");
        assert_eq!(e.class_name(), "RuntimeError");
        assert_eq!(e.to_string(), "boom");
        let any = e.into_any();
        assert!(crate::py::exceptions::downcast::<BuiltinError>(&any).is_some());
        assert_eq!(
            o.seen,
            vec![
                saw_err("main", "ModelHTTPError"),
                saw_err("backup", "RuntimeError")
            ]
        );
        // default fallback_on: UnexpectedModelBehavior is not covered
        let o = case(vec![unexpected("Invalid response")], vec![ok()], None);
        let e = o.error.expect("UnexpectedModelBehavior");
        assert_eq!(e.class_name(), "UnexpectedModelBehavior");
        assert_eq!(e.to_string(), "Invalid response");
        assert_eq!(o.seen, vec![saw_err("main", "UnexpectedModelBehavior")]);
    }

    #[test]
    fn test_function_model_name_and_usage_estimate() {
        let params = ModelRequestParameters {
            function_tools: vec![tool_def("lookup")],
        };
        // "text only" of probe agent_loop.py: 56 in, 5 out; the name is set on the answer
        let seen_info = Rc::new(RefCell::new(None));
        let keep = seen_info.clone();
        let f = FunctionModel::new(move |_messages, info| {
            *keep.borrow_mut() = Some(info.clone());
            let mut r =
                ModelResponse::new(vec![TextPart::new("Here is the documentation: ...").into()]);
            r.model_name = Some("other".to_string());
            Ok(r)
        });
        assert_eq!(f.model_name(), "function:<lambda>:");
        assert_eq!(f.settings(), None);
        let messages: Vec<ModelMessage> = vec![ModelRequest::new(vec![
            ModelRequestPart::SystemPrompt(SystemPromptPart::new("You write documentation.")),
            ModelRequestPart::UserPrompt(UserPromptPart::new("document it")),
        ])
        .into()];
        let given = ModelSettings::max_tokens(5);
        let r = crate::rt::block_on(f.request(&messages, Some(&given), &params)).unwrap();
        assert_eq!(r.model_name.as_deref(), Some("function:<lambda>:"));
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (56, 5));
        assert_eq!(r.usage.cache_read_tokens, 0);
        let info = seen_info.borrow().clone().unwrap();
        assert_eq!(info.function_tools, vec![tool_def("lookup")]);
        assert_eq!(info.model_settings, Some(ModelSettings::max_tokens(5)));
        let _ = crate::rt::block_on(f.request(&messages, None, &params)).unwrap();
        assert_eq!(seen_info.borrow().clone().unwrap().model_settings, None);

        // every kind of part (asked of the old library: RequestUsage(input_tokens=80, output_tokens=20))
        let f = FunctionModel::new(|_, _| Ok(ModelResponse::new(vec![TextPart::new("").into()])))
            .with_model_name("main");
        assert_eq!(f.model_name(), "main");
        let mut thinking = ThinkingPart::default();
        thinking.content = "hmm, ok".to_string();
        let mut dict = serde_json::Map::new();
        dict.insert("command".into(), "create".into());
        dict.insert("path".into(), "./a.md".into());
        let conversation: Vec<ModelMessage> = vec![
            ModelRequest::new(vec![
                ModelRequestPart::SystemPrompt(SystemPromptPart::new("You write documentation.")),
                ModelRequestPart::UserPrompt(UserPromptPart::new("document it")),
            ])
            .into(),
            ModelResponse::new(vec![
                TextPart::new("I will write.").into(),
                ToolCallPart::with_id("str_replace_editor", Some(ToolCallArgs::Dict(dict)), "c1")
                    .into(),
            ])
            .into(),
            ModelRequest::new(vec![
                ModelRequestPart::ToolReturn(ToolReturnPart::new(
                    "str_replace_editor",
                    "File created: x.md",
                    "c1",
                )),
                ModelRequestPart::RetryPrompt(RetryPromptPart::new(
                    RetryContent::Text("bad thing".into()),
                    Some("t"),
                    Some("c2"),
                )),
                ModelRequestPart::RetryPrompt(RetryPromptPart::new(
                    RetryContent::Text("no tool".into()),
                    None,
                    Some("c3"),
                )),
            ])
            .into(),
            ModelResponse::new(vec![
                thinking.into(),
                ToolCallPart::with_id("t", None, "c4").into(),
                ToolCallPart::with_id("t", Some(ToolCallArgs::Json("{\"a\": 1}".into())), "c5")
                    .into(),
            ])
            .into(),
        ];
        let r =
            crate::rt::block_on(f.request(&conversation, None, &ModelRequestParameters::default()))
                .unwrap();
        assert_eq!(r.model_name.as_deref(), Some("main"));
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (80, 20));

        // an answer with a usage keeps it
        let f = FunctionModel::new(|_, _| {
            let mut r = ModelResponse::new(vec![TextPart::new("ok").into()]);
            r.usage.output_tokens = 3;
            Ok(r)
        });
        let r = crate::rt::block_on(f.request(&messages, None, &params)).unwrap();
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (0, 3));

        // the function's error is the model's error, unchanged
        let f = FunctionModel::new(|_, _| {
            Err(ModelError::other(BuiltinError::RuntimeError("boom".into())))
        });
        let e = crate::rt::block_on(f.request(&messages, None, &params)).unwrap_err();
        assert_eq!(
            (e.class_name(), e.to_string()),
            ("RuntimeError", "boom".to_string())
        );
        assert!(f.as_any().downcast_ref::<FunctionModel>().is_some());

        // the word count of the library's split
        assert_eq!(estimate_string_tokens(""), 0);
        assert_eq!(estimate_string_tokens("   "), 1);
        assert_eq!(estimate_string_tokens("a,  b"), 2);
        assert_eq!(estimate_string_tokens(",a"), 2);
        assert_eq!(estimate_string_tokens("{}"), 1);
        assert_eq!(estimate_string_tokens("{\"a\": 1}"), 3);
    }
}

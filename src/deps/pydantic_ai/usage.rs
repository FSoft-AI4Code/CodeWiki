//! `pydantic_ai.usage`: `RequestUsage`, `RunUsage`, `UsageLimits`.

/// `pydantic_ai.usage.RequestUsage`: the usage of ONE model request. Default: all zero.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RequestUsage {
    /// Cache reads included.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// The provider's other integer counts (`reasoning_tokens`, `cache_creation_input_tokens`, ..).
    #[serde(default)]
    pub details: indexmap::IndexMap<String, i64>,
}

impl RequestUsage {
    /// `input_tokens + output_tokens`.
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }

    /// Always 1.
    pub fn requests(&self) -> u64 {
        1
    }

    /// `usage.has_values()`: a token count is not zero or there is a detail (Python tests
    /// `any(asdict(self).values())`, and a dict with keys is true whatever its values).
    pub fn has_values(&self) -> bool {
        self.input_tokens != 0
            || self.output_tokens != 0
            || self.cache_read_tokens != 0
            || self.cache_write_tokens != 0
            || !self.details.is_empty()
    }
}

/// `pydantic_ai.usage.RunUsage` (`result.usage`): the usage of a whole run. Default: all zero.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RunUsage {
    /// Model requests that gave an answer.
    pub requests: u64,
    /// Tool calls that ran to a normal return.
    pub tool_calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub details: indexmap::IndexMap<String, i64>,
}

impl RunUsage {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }

    /// Adds one answer's usage: the token counts and details, and `requests += 1`.
    pub fn incr(&mut self, usage: &RequestUsage) {
        self.requests += usage.requests();
        self.input_tokens += usage.input_tokens;
        self.cache_write_tokens += usage.cache_write_tokens;
        self.cache_read_tokens += usage.cache_read_tokens;
        self.output_tokens += usage.output_tokens;
        add_details(&mut self.details, &usage.details);
    }
}

/// `_incr_usage_tokens` for the details: added key by key, a new key at the end.
fn add_details(into: &mut indexmap::IndexMap<String, i64>, more: &indexmap::IndexMap<String, i64>) {
    for (key, value) in more {
        *into.entry(key.clone()).or_insert(0) += *value;
    }
}

/// `usage + more`: every count added, details added key by key.
impl std::ops::Add for RunUsage {
    type Output = RunUsage;

    fn add(mut self, rhs: RunUsage) -> RunUsage {
        self += rhs;
        self
    }
}

impl std::ops::AddAssign for RunUsage {
    fn add_assign(&mut self, rhs: RunUsage) {
        self.requests += rhs.requests;
        self.tool_calls += rhs.tool_calls;
        self.input_tokens += rhs.input_tokens;
        self.cache_write_tokens += rhs.cache_write_tokens;
        self.cache_read_tokens += rhs.cache_read_tokens;
        self.output_tokens += rhs.output_tokens;
        add_details(&mut self.details, &rhs.details);
    }
}

/// `pydantic_ai.usage.UsageLimits(request_limit=N)`. `None`: no limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLimits {
    pub request_limit: Option<u32>,
}

/// `UsageLimits()`: `request_limit` 50. A run that gets no limits uses this value.
impl Default for UsageLimits {
    fn default() -> Self {
        UsageLimits {
            request_limit: Some(50),
        }
    }
}

impl UsageLimits {
    pub fn new(request_limit: Option<u32>) -> UsageLimits {
        UsageLimits { request_limit }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_request_usage_totals() {
        // probe agent_loop.py, "RequestUsage" and "ModelResponse defaults"
        let u = RequestUsage {
            input_tokens: 100,
            output_tokens: 20,
            cache_read_tokens: 40,
            ..RequestUsage::default()
        };
        assert_eq!(u.total_tokens(), 120);
        assert_eq!(u.requests(), 1);
        assert!(u.has_values());
        let zero = RequestUsage::default();
        assert_eq!(zero.total_tokens(), 0);
        assert!(!zero.has_values());
        let mut only_detail = RequestUsage::default();
        only_detail
            .details
            .insert("reasoning_tokens".to_string(), 0);
        assert!(only_detail.has_values());
    }

    #[test]
    fn test_run_usage_incr_and_add() {
        let mut run = RunUsage::default();
        let mut a = RequestUsage {
            input_tokens: 100,
            output_tokens: 20,
            cache_read_tokens: 40,
            cache_write_tokens: 5,
            ..RequestUsage::default()
        };
        a.details.insert("reasoning_tokens".to_string(), 7);
        run.incr(&a);
        let mut b = RequestUsage {
            input_tokens: 10,
            output_tokens: 2,
            ..RequestUsage::default()
        };
        b.details.insert("cached".to_string(), 1);
        b.details.insert("reasoning_tokens".to_string(), 3);
        run.incr(&b);
        assert_eq!(run.requests, 2);
        assert_eq!(run.tool_calls, 0);
        assert_eq!(run.input_tokens, 110);
        assert_eq!(run.output_tokens, 22);
        assert_eq!(run.cache_read_tokens, 40);
        assert_eq!(run.cache_write_tokens, 5);
        assert_eq!(run.total_tokens(), 132);
        let keys: Vec<&String> = run.details.keys().collect();
        assert_eq!(keys, ["reasoning_tokens", "cached"]);
        assert_eq!(run.details["reasoning_tokens"], 10);

        let other = RunUsage {
            requests: 1,
            tool_calls: 3,
            input_tokens: 1,
            output_tokens: 1,
            cache_read_tokens: 1,
            cache_write_tokens: 1,
            details: [("cached".to_string(), 2)].into_iter().collect(),
        };
        let sum = run.clone() + other.clone();
        assert_eq!(sum.requests, 3);
        assert_eq!(sum.tool_calls, 3);
        assert_eq!(sum.input_tokens, 111);
        assert_eq!(sum.output_tokens, 23);
        assert_eq!(sum.cache_read_tokens, 41);
        assert_eq!(sum.cache_write_tokens, 6);
        assert_eq!(sum.details["cached"], 3);
        let mut acc = run;
        acc += other;
        assert_eq!(acc, sum);
    }

    #[test]
    fn test_usage_limits_default() {
        assert_eq!(UsageLimits::default().request_limit, Some(50));
        assert_eq!(UsageLimits::new(Some(2)).request_limit, Some(2));
        assert_eq!(UsageLimits::new(None).request_limit, None);
    }
}

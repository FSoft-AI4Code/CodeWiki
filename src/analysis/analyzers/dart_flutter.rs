//! Flutter, Riverpod, Bloc and GoRouter knowledge for the Dart analyzer.
//!
//! Pure tables and classifiers; the analyzer decides where to apply them.
//! Classification is by declared supertype name, so only direct framework
//! subclasses and same-file subclass chains are recognised.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::py::re::{self, Pattern};

/// The 17 Flutter widget base classes (`StatelessWidget`, `ConsumerWidget`, ..).
pub static FLUTTER_WIDGET_BASES: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "StatelessWidget",
        "StatefulWidget",
        "ConsumerWidget",
        "ConsumerStatefulWidget",
        "HookWidget",
        "HookConsumerWidget",
        "StatefulHookWidget",
        "StatefulHookConsumerWidget",
        "InheritedWidget",
        "InheritedNotifier",
        "InheritedModel",
        "RenderObjectWidget",
        "LeafRenderObjectWidget",
        "SingleChildRenderObjectWidget",
        "MultiChildRenderObjectWidget",
        "ProxyWidget",
        "ParentDataWidget",
    ]
    .into_iter()
    .collect()
});

/// `State`, `ConsumerState`.
pub static FLUTTER_STATE_BASES: LazyLock<BTreeSet<&'static str>> =
    LazyLock::new(|| ["State", "ConsumerState"].into_iter().collect());

/// Base class -> kind (`notifier`, `bloc`, `cubit`). 14 entries, in the source's order.
pub static STATE_MANAGEMENT_BASES: LazyLock<IndexMap<&'static str, &'static str>> =
    LazyLock::new(|| {
        [
            ("ChangeNotifier", "notifier"),
            ("ValueNotifier", "notifier"),
            ("Notifier", "notifier"),
            ("AsyncNotifier", "notifier"),
            ("StreamNotifier", "notifier"),
            ("FamilyNotifier", "notifier"),
            ("FamilyAsyncNotifier", "notifier"),
            ("AutoDisposeNotifier", "notifier"),
            ("AutoDisposeAsyncNotifier", "notifier"),
            ("StateNotifier", "notifier"),
            ("Bloc", "bloc"),
            ("HydratedBloc", "bloc"),
            ("Cubit", "cubit"),
            ("HydratedCubit", "cubit"),
        ]
        .into_iter()
        .collect()
    });

/// `riverpod`, `Riverpod`.
pub static RIVERPOD_ANNOTATIONS: LazyLock<BTreeSet<&'static str>> =
    LazyLock::new(|| ["riverpod", "Riverpod"].into_iter().collect());

/// `watch`, `read`, `listen`, `listenManual`, `invalidate`, `refresh`, `exists`.
pub static REF_METHODS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "watch",
        "read",
        "listen",
        "listenManual",
        "invalidate",
        "refresh",
        "exists",
    ]
    .into_iter()
    .collect()
});

/// Methods whose instantiations are the widget's composition: any method name
/// starting with `build`/`_build` (build, buildHeader, _buildRow, builder) plus
/// `createState()`. `^(_?build\w*|createState)$`, no flags.
pub static COMPOSITION_METHOD_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^(_?build\w*|createState)$", re::NONE));

/// The start of a constructor call: an optional `const` / `new`, a capitalised name, `.name` parts,
/// type arguments, then `(`.
static INITIALIZER_CTOR_RE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"\A\s*(?:const\s+|new\s+)?([A-Z]\w*)(?:\.\w+)*\s*(?:<[^()]*>)?\s*\(",
        re::DOTALL,
    )
});

const PROVIDER_SUFFIX: &str = "Provider";

/// `Node::node_type` of a class with `@riverpod` / `@Riverpod`.
pub const RIVERPOD_NOTIFIER_TYPE: &str = "riverpod notifier";
/// `Node::node_type` of a top-level function with `@riverpod` / `@Riverpod`.
pub const RIVERPOD_PROVIDER_TYPE: &str = "riverpod provider";

/// The 36 Riverpod provider constructors: `{prefix}{kind}Provider` for the prefixes "", `AutoDispose`,
/// `Family`, `AutoDisposeFamily` and the kinds "", `Future`, `Stream`, `State`, `StateNotifier`,
/// `ChangeNotifier`, `Notifier`, `AsyncNotifier`, `StreamNotifier`.
pub static PROVIDER_CONSTRUCTORS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "Provider",
        "FutureProvider",
        "StreamProvider",
        "StateProvider",
        "StateNotifierProvider",
        "ChangeNotifierProvider",
        "NotifierProvider",
        "AsyncNotifierProvider",
        "StreamNotifierProvider",
        "AutoDisposeProvider",
        "AutoDisposeFutureProvider",
        "AutoDisposeStreamProvider",
        "AutoDisposeStateProvider",
        "AutoDisposeStateNotifierProvider",
        "AutoDisposeChangeNotifierProvider",
        "AutoDisposeNotifierProvider",
        "AutoDisposeAsyncNotifierProvider",
        "AutoDisposeStreamNotifierProvider",
        "FamilyProvider",
        "FamilyFutureProvider",
        "FamilyStreamProvider",
        "FamilyStateProvider",
        "FamilyStateNotifierProvider",
        "FamilyChangeNotifierProvider",
        "FamilyNotifierProvider",
        "FamilyAsyncNotifierProvider",
        "FamilyStreamNotifierProvider",
        "AutoDisposeFamilyProvider",
        "AutoDisposeFamilyFutureProvider",
        "AutoDisposeFamilyStreamProvider",
        "AutoDisposeFamilyStateProvider",
        "AutoDisposeFamilyStateNotifierProvider",
        "AutoDisposeFamilyChangeNotifierProvider",
        "AutoDisposeFamilyNotifierProvider",
        "AutoDisposeFamilyAsyncNotifierProvider",
        "AutoDisposeFamilyStreamNotifierProvider",
    ]
    .into_iter()
    .collect()
});

/// The Flutter kind of a class from the name it extends: `"widget"` (a widget base, or a name in
/// `local_widgets`), `"state"`, or the value of `STATE_MANAGEMENT_BASES`. `None` for `None`, for an
/// empty name and for any other name.
pub fn classify_class(
    extends: Option<&str>,
    local_widgets: &BTreeSet<String>,
) -> Option<&'static str> {
    let extends = extends.filter(|e| !e.is_empty())?;
    if FLUTTER_WIDGET_BASES.contains(extends) || local_widgets.contains(extends) {
        return Some("widget");
    }
    if FLUTTER_STATE_BASES.contains(extends) {
        return Some("state");
    }
    STATE_MANAGEMENT_BASES.get(extends).copied()
}

/// The kind of a top-level variable from the text after its `=`: `"provider"` for a call of a name of
/// `PROVIDER_CONSTRUCTORS`, `"router"` for `GoRouter`, else `None`.
pub fn classify_top_level_initializer(text: &str) -> Option<&'static str> {
    let found = INITIALIZER_CTOR_RE.match_(text)?;
    let constructor = found.group(1)?;
    if PROVIDER_CONSTRUCTORS.contains(constructor) {
        return Some("provider");
    }
    if constructor == "GoRouter" {
        return Some("router");
    }
    None
}

/// Declarations riverpod_generator may have generated `callee` from: `fooProvider` comes from
/// function `foo` or class `Foo` (Riverpod 2 and 3), or class `FooNotifier` (Riverpod 3 drops the
/// suffix). `fooProvider` -> `["foo", "Foo", "FooNotifier"]`.
pub fn provider_alias_candidates(callee: &str) -> Vec<String> {
    if callee.contains('.') {
        return Vec::new();
    }
    let Some(stem) = callee.strip_suffix(PROVIDER_SUFFIX) else {
        return Vec::new();
    };
    let mut chars = stem.chars();
    let Some(first) = chars.next() else {
        return Vec::new();
    };
    // Python's `str.upper()` of one character may give more than one (`ß` -> `SS`).
    let upper: String = first.to_uppercase().chain(chars).collect();
    let notifier = format!("{upper}Notifier");
    vec![stem.to_string(), upper, notifier]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_constructors_are_36() {
        assert_eq!(PROVIDER_CONSTRUCTORS.len(), 36);
        assert_eq!(FLUTTER_WIDGET_BASES.len(), 17);
        assert_eq!(STATE_MANAGEMENT_BASES.len(), 14);
    }

    #[test]
    fn classify_class_cases() {
        let mut local = BTreeSet::new();
        local.insert("MyBase".to_string());
        assert_eq!(classify_class(None, &local), None);
        assert_eq!(classify_class(Some(""), &local), None);
        assert_eq!(
            classify_class(Some("StatelessWidget"), &local),
            Some("widget")
        );
        assert_eq!(classify_class(Some("MyBase"), &local), Some("widget"));
        assert_eq!(classify_class(Some("ConsumerState"), &local), Some("state"));
        assert_eq!(classify_class(Some("HydratedCubit"), &local), Some("cubit"));
        assert_eq!(classify_class(Some("Other"), &local), None);
    }

    #[test]
    fn classify_initializer_cases() {
        assert_eq!(
            classify_top_level_initializer(" FutureProvider.family<int, int>((ref, id) => 1)"),
            Some("provider")
        );
        assert_eq!(
            classify_top_level_initializer("const\n GoRouter(routes: [])"),
            Some("router")
        );
        assert_eq!(
            classify_top_level_initializer("Provider((ref) => 1)"),
            Some("provider")
        );
        assert_eq!(classify_top_level_initializer("Foo()"), None);
        assert_eq!(classify_top_level_initializer("fooProvider"), None);
    }

    #[test]
    fn alias_candidates() {
        assert_eq!(
            provider_alias_candidates("fooProvider"),
            vec!["foo", "Foo", "FooNotifier"]
        );
        assert_eq!(
            provider_alias_candidates("ßProvider"),
            vec!["ß", "SS", "SSNotifier"]
        );
        assert!(provider_alias_candidates("Provider").is_empty());
        assert!(provider_alias_candidates("a.fooProvider").is_empty());
        assert!(provider_alias_candidates("foo").is_empty());
    }

    #[test]
    fn composition_re() {
        assert!(COMPOSITION_METHOD_RE.match_("_buildRow").is_some());
        assert!(COMPOSITION_METHOD_RE.match_("createState").is_some());
        assert!(COMPOSITION_METHOD_RE.match_("rebuild").is_none());
    }
}

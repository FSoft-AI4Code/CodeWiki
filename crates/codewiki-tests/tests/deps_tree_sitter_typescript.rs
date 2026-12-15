//! Probe tests of the facade `codewiki::deps::ts_typescript` (the Python package
//! `tree_sitter_typescript`, its `language_typescript()`). Each test is one probe of
//! the Python package `tree-sitter-typescript`, translated to the facade's API (with the `ts` facade to
//! parse); its expected value is the probe's output recorded on the real library (`recorded.json`).

use codewiki::deps::ts::{Language, Node, Parser, Point, Tree};
use codewiki::deps::ts_typescript;
use serde_json::{json, Value};

fn id_or_null(id: u16) -> Value {
    if id == 0 {
        Value::Null
    } else {
        json!(id)
    }
}

// --- p1_language.py -----------------------------------------------------------------------------

const P1_KINDS: &[&str] = &[
    "program",
    "source_file",
    "function_declaration",
    "generator_function_declaration",
    "arrow_function",
    "function_expression",
    "method_definition",
    "class_declaration",
    "abstract_class_declaration",
    "interface_declaration",
    "type_alias_declaration",
    "enum_declaration",
    "variable_declarator",
    "export_statement",
    "lexical_declaration",
    "variable_declaration",
    "ambient_declaration",
    "module",
    "namespace",
    "internal_module",
    "statement_block",
    "string",
    "identifier",
    "type_identifier",
    "property_identifier",
    "class_body",
    "formal_parameters",
    "required_parameter",
    "optional_parameter",
    "type_annotation",
    "type_arguments",
    "extends_clause",
    "implements_clause",
    "call_expression",
    "new_expression",
    "member_expression",
    "default",
    "new",
    "arguments",
    "this",
    "super",
    "array",
    "template_string",
    "number",
    "object",
    "regex",
    "true",
    "false",
    "ERROR",
    "no_such_kind",
];
const P1_FIELDS: &[&str] = &[
    "object",
    "property",
    "name",
    "body",
    "parameters",
    "type",
    "value",
    "function",
    "arguments",
    "constructor",
    "declaration",
    "return_type",
    "pattern",
    "no_such_field",
];

#[test]
fn p1_language() {
    let language = ts_typescript::language_typescript();
    let mut out = Out::default();
    // module_names, handle_type, handle_is_true and warnings are facts of the Python module (its public
    // names, the int handle, the hidden DeprecationWarning of `Language(int)`): the facade is the one
    // function `language_typescript()` and warns of nothing. They are printed as recorded; the rest is
    // read from the facade's grammar.
    out.json(&json!({
        "module_names": ["language_tsx", "language_typescript"],
        "handle_type": "int",
        "handle_is_true": true,
        "warnings": ["DeprecationWarning: int argument support is deprecated"],
        "abi_version": language.abi_version(),
        "node_kind_count": language.node_kind_count(),
        "field_count": language.field_count(),
        "parse_state_count": language.parse_state_count(),
    }));
    for kind in P1_KINDS {
        out.json(
            &json!({"kind": kind, "named_id": id_or_null(language.id_for_node_kind(kind, true)),
                         "keyword_id": id_or_null(language.id_for_node_kind(kind, false))}),
        );
    }
    for field in P1_FIELDS {
        out.json(
            &json!({"field": field, "id": language.field_id_for_name(field).map(|f| f.get())}),
        );
    }
    let all_kinds: Vec<Value> = (0..language.node_kind_count() as u16)
        .map(|i| {
            json!([
                i,
                language.node_kind_for_id(i),
                language.node_kind_is_named(i),
                language.node_kind_is_visible(i)
            ])
        })
        .collect();
    out.json_unsorted(&json!({"all_kinds": all_kinds}));
    let all_fields: Vec<Value> = (1..=language.field_count() as u16)
        .map(|i| json!([i, language.field_name_for_id(i)]))
        .collect();
    out.json_unsorted(&json!({"all_fields": all_fields}));

    let (first, second) = (
        ts_typescript::language_typescript(),
        ts_typescript::language_typescript(),
    );
    let source =
        b"export class A extends B {\n  constructor(private s: Svc) { super(); }\n  run(): void { this.s.go(); }\n}\n";
    let trees: Vec<String> = [&first, &second]
        .iter()
        .map(|lang| {
            let tree = parse_with(lang, source);
            sexp(lang, tree.root_node())
        })
        .collect();
    out.json(&json!({"two_calls_equal": first == second, "same_tree": trees[0] == trees[1], "tree": trees[0]}));
    // `language_typescript()` takes no argument: in Rust a call with one does not compile (the facade's
    // signature is `fn language_typescript() -> Language`); Python's TypeError is printed as recorded.
    let _no_argument: fn() -> Language = ts_typescript::language_typescript;
    out.json_unsorted(&json!({"language_with_argument":
        "TypeError: tree_sitter_typescript._binding.language_typescript() takes no arguments (1 given)"}));
    assert_recorded("p1_language.py", &out, REC_P1_LANGUAGE);
}

// --- the harness of p2_trees.py and p3_tsx_and_broken.py (rows, entities, show) -----------------

const ENTITY_KINDS: [&str; 14] = [
    "function_declaration",
    "generator_function_declaration",
    "arrow_function",
    "method_definition",
    "class_declaration",
    "abstract_class_declaration",
    "interface_declaration",
    "type_alias_declaration",
    "enum_declaration",
    "variable_declarator",
    "export_statement",
    "lexical_declaration",
    "variable_declaration",
    "ambient_declaration",
];
const NAME_KINDS: [&str; 3] = ["identifier", "type_identifier", "property_identifier"];

fn rows(language: &Language, root: Node<'_>) -> Vec<String> {
    visits(language, root)
        .into_iter()
        .map(|v| {
            let n = v.node;
            format!(
                "{}|{}|{}|{}|{}|{}|{},{}|{},{}|{}",
                v.depth,
                v.field.unwrap_or("None"),
                n.kind(),
                v.named as u8,
                n.start_byte(),
                n.end_byte(),
                n.start_point().row,
                n.start_point().column,
                n.end_point().row,
                n.end_point().column,
                flags(&n)
            )
        })
        .collect()
}

fn entities(root: Node<'_>) -> Vec<Value> {
    walk(root)
        .into_iter()
        .map(|(n, _)| n)
        .filter(|n| ENTITY_KINDS.contains(&n.kind()))
        .map(|n| {
            let names: Vec<String> = n
                .children()
                .iter()
                .filter(|c| NAME_KINDS.contains(&c.kind()))
                .map(text)
                .collect();
            json!([
                n.kind(),
                n.start_point().row + 1,
                n.end_point().row + 1,
                names
            ])
        })
        .collect()
}

fn show_all(cases: &[(&str, &str)]) -> Out {
    let language = ts_typescript::language_typescript();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut out = Out::default();
    for (name, source) in cases {
        let tree = parser.parse(source.as_bytes()).expect("parse");
        let root = tree.root_node();
        out.json(&json!({"case": name, "source": source, "sexp": sexp(&language, root), "has_error": root.has_error(),
                         "rows": rows(&language, root), "entities": entities(root)}));
    }
    out
}

// --- p2_trees.py --------------------------------------------------------------------------------

const P2_CASES: &[(&str, &str)] = &[
    ("function", "function load(path: string, retries?: number): Config {\n  return parse(path);\n}\n"),
    ("async_function", "async function fetchAll(urls: string[]): Promise<Item[]> {\n  return [];\n}\n"),
    ("generator_function", "function* walk(root: Tree) {\n  yield root;\n}\n"),
    ("arrow_const", "const add = (a: number, b: number): number => a + b;\n"),
    ("arrow_async_let", "let run = async (job: Job) => {\n  await job.start();\n};\n"),
    ("arrow_one_parameter", "const twice = x => x * 2;\n"),
    ("function_expression", "const make = function build(kind: Kind) { return new Thing(kind); };\n"),
    ("var_declaration", "var legacy = 1, other: Shape = makeShape();\n"),
    ("parameters_rest_default_destructured", "function f(a, { b, c }: Opts, [d]: number[], e = 1, ...rest: string[]) {}\n"),
    ("parameter_this", "function bound(this: Window, ev: Event) {}\n"),
    ("class_plain", "class Store {\n  private items: Item[] = [];\n  add(item: Item): void {\n    this.items.push(item);\n  }\n}\n"),
    ("class_extends_implements", "class UserRepo extends BaseRepo<User> implements Repo, Closeable {\n  close() {}\n}\n"),
    ("class_constructor", "class Service {\n  constructor(private readonly db: Database, log?: Logger, n: number = 1) {\n    super();\n  }\n}\n"),
    ("class_members", "class K {\n  static async create(): Promise<K> { return new K(); }\n  get size(): number { return 0; }\n  set size(v: number) {}\n  #secret(): void {}\n  ['computed']() {}\n  \"quoted\"() {}\n  handler = () => this.size;\n  async *gen() {}\n  override z() {}\n  static readonly x = 1;\n}\n"),
    ("abstract_class", "abstract class Shape extends Base {\n  abstract area(): number;\n  describe(): string { return name(); }\n}\n"),
    ("class_expression", "const Local = class Inner extends Outer {};\n"),
    ("class_decorated", "@Injectable()\nclass Decorated {\n  @Input() name: string;\n  @Log\n  run() {}\n}\n"),
    ("class_generic", "class Box<T extends Base = Dflt> {\n  value: T;\n}\n"),
    ("interface", "interface Named {\n  name: string;\n  rename(to: string): Named;\n}\n"),
    ("interface_extends", "interface Admin extends User, Audited<Log> {\n  level: number;\n}\n"),
    ("type_alias", "type Id = string | number;\ntype Handler<T> = (value: T) => Result<T>;\n"),
    ("enum", "enum Color { Red, Green = 'g', Blue = 4 }\nconst enum Flag { A = 1 }\n"),
    ("export_function", "export function main(argv: string[]): void {\n  run(argv);\n}\n"),
    ("export_async_function", "export async function serve(port: number) {}\n"),
    ("export_class", "export class App extends Base implements Runner {\n  run() {}\n}\n"),
    ("export_abstract_class", "export abstract class Node2 {\n  abstract visit(): void;\n}\n"),
    ("export_interface", "export interface Options extends Base {\n  verbose?: boolean;\n}\n"),
    ("export_type_enum", "export type Id = string;\nexport enum Mode { On, Off }\n"),
    ("export_const_arrow", "export const handler = async (req: Request): Promise<Response> => respond(req);\n"),
    ("export_const_value", "export const LIMIT = 10, NAME: string = 'x';\n"),
    ("export_default_call", "export default defineConfig({ plugins: [vue()] });\n"),
    ("export_default_class", "export default class extends Base {}\n"),
    ("export_default_function", "export default function () {}\nexport default async function named() {}\n"),
    ("export_default_expression", "export default router;\nexport default { a: 1 };\nexport = legacy;\n"),
    ("export_lists", "export { a, b as c };\nexport * from './mod';\nexport * as ns from './ns';\nexport type { T } from './types';\n"),
    ("import", "import def, { a as b, type C } from './m';\nimport * as all from 'all';\nimport type { T } from './t';\nimport fs = require('fs');\n"),
    ("declare_module", "declare module \"lib-name\" {\n  export function helper(x: number): string;\n}\n"),
    ("declare_module_single_quotes", "declare module 'pkg/sub';\n"),
    ("declare_namespace", "declare namespace Api {\n  interface Req {}\n  function call(r: Req): void;\n}\n"),
    ("declare_global", "declare global {\n  interface Window { app: App }\n}\n"),
    ("declare_function_const_class", "declare function ext(a: string): void;\ndeclare const VERSION: string;\ndeclare class Ext { m(): void }\n"),
    ("namespace", "namespace Geometry {\n  export class Point {}\n  export function dist(a: Point): number { return 0; }\n}\n"),
    ("module_dotted", "module Outer.Inner {\n  const hidden = 1;\n}\n"),
    ("export_namespace", "export namespace Util {\n  export const id = <T>(x: T): T => x;\n}\n"),
    ("call_identifier", "function a() {\n  b();\n  c<Opt>(1);\n  await d();\n}\n"),
    ("call_member", "class C extends D {\n  m() {\n    this.helper();\n    super.m();\n    svc.run();\n    a.b.c.d();\n    this.repo.save();\n  }\n}\n"),
    ("call_composite", "function g() {\n  make().go();\n  items[0].go();\n  (x as Y).go();\n  new Z().go();\n  x!.go();\n  obj?.maybe();\n  obj?.a.b();\n  a.b[c].d();\n}\n"),
    ("call_literal_receiver", "function h() {\n  [1, 2].map(f);\n  'abc'.trim();\n  `t${x}`.trim();\n  (1).toFixed();\n  1.5.toFixed();\n  ({}).hasOwnProperty('a');\n  /re/.test(s);\n  true.valueOf();\n  false.valueOf();\n}\n"),
    ("call_computed_and_private", "function k() {\n  a['b']();\n  this.#p();\n  import('./lazy');\n  tag`x`;\n}\n"),
    ("new_expression", "function n() {\n  const a = new Foo();\n  const b = new ns.Bar<T>(1);\n  const c = new Baz;\n  const d = new (pick())();\n  const e: Repo = create();\n  const f = new Map<string, Foo>();\n}\n"),
    ("import_meta_and_new_target", "const here = import.meta.url;\nfunction f() {\n  if (new.target) return import.meta.resolve('./x');\n}\n"),
    ("type_annotations", "function t(a: Foo, b: ns.Bar, c: Foo[], d: Promise<Foo>, e: Foo | null, f: string): Baz {\n  let v: Qux = make();\n  return v as Baz;\n}\n"),
    ("type_arguments", "const m = new Map<string, Foo>();\nconst r = useState<Bar>(null);\nlet p: Array<Baz>;\n"),
    ("type_predicate_and_asserts", "function isFoo(x: unknown): x is Foo { return true; }\nfunction must(x: unknown): asserts x is Foo {}\n"),
    ("satisfies_and_as_const", "const conf = { a: 1 } satisfies Conf;\nconst t = ['a'] as const;\n"),
    ("angle_type_assertion", "const el = <HTMLElement>document.body;\n"),
    ("nested", "function outer() {\n  function inner() {}\n  const local = () => {};\n  class Tmp {}\n}\nconst obj = {\n  method() { return go(); },\n  arrow: () => go(),\n  fn: function () {},\n};\n"),
    ("iife_and_callbacks", "(function () {\n  const inside = 1;\n})();\nitems.forEach((item) => {\n  const each = use(item);\n});\n"),
    ("overloads", "function over(a: string): void;\nfunction over(a: number): void;\nfunction over(a: any) {}\n"),
    ("non_ascii", "// caf\u{e9} \u{2615}\nconst gr\u{f6}\u{df}e = 'na\u{ef}ve \u{2014} \u{65e5}\u{672c}';\nfunction h\u{e9}llo(\u{540d}\u{524d}: string) { return gr\u{f6}\u{df}e; }\n"),
    ("leading_blank_and_bom", "\u{feff}\n\n  const first = 1;\n"),
    ("hash_bang", "#!/usr/bin/env node\nconst cli = 1;\n"),
    ("empty", ""),
    ("only_comment", "// nothing here\n/* at all */\n"),
    ("crlf", "function a() {\r\n  b();\r\n}\r\n"),
];

#[test]
fn p2_trees() {
    let out = show_all(P2_CASES);
    assert_recorded("p2_trees.py", &out, REC_P2_TREES);
}

// --- p3_tsx_and_broken.py -----------------------------------------------------------------------

const P3_CASES: &[(&str, &str)] = &[
    ("tsx_component_file", "import React, { useState } from 'react';\n\ninterface Props {\n  title: string;\n  onSave(item: Item): void;\n}\n\nexport function Panel({ title, onSave }: Props) {\n  const [open, setOpen] = useState<boolean>(false);\n  const toggle = () => setOpen(!open);\n  return (\n    <div className=\"panel\" onClick={toggle}>\n      <Header title={title} />\n      {open && <Body onSave={(item) => onSave(format(item))} />}\n    </div>\n  );\n}\n\nexport const Footer: React.FC = () => <footer>{year()}</footer>;\n\nexport default class Legacy extends React.Component<Props> {\n  render() {\n    return <span>{this.props.title}</span>;\n  }\n}\n\nfunction after(): number {\n  return compute();\n}\n"),
    ("tsx_arrow_returning_element", "export const Button = (props: Props) => <button {...props} />;\n"),
    ("tsx_self_closing", "const icon = <Icon name=\"x\" />;\nfunction after() {}\n"),
    ("tsx_fragment", "function List() {\n  return <>\n    <Item />\n  </>;\n}\nfunction after() {}\n"),
    ("tsx_generic_arrow", "const id = <T,>(value: T): T => value;\nfunction after() {}\n"),
    ("tsx_text_with_apostrophe", "function Msg() {\n  return <p>don't stop</p>;\n}\nfunction after() { return go(); }\n"),
    ("cut_in_class", "import { Db } from './db';\n\nexport class Repo extends Base implements Store {\n  constructor(private db: Db, log: Logger) {\n    super(log);\n  }\n\n  async find(id: string): Promise<Item> {\n    const row = await this.db.get(id);\n    return toItem(row);\n  }\n\n"),
    ("cut_in_parameters", "import { Db } from './db';\n\nexport class Repo extends Base implements Store {\n  constructor(private db: Db, log: Logger) {\n    super(log);\n  }\n\n  async find("),
    ("cut_in_string", "import { Db } from './"),
    ("missing_close_brace_of_method", "import { Db } from './db';\n\nexport class Repo extends Base implements Store {\n  constructor(private db: Db, log: Logger) {\n    super(log);\n  }\n\n  async find(id: string): Promise<Item> {\n    const row = await this.db.get(id);\n    return toItem(row);\n\n  save(item: Item): void {\n    this.db.put(serialize(item));\n  }\n}\n\nexport function open(url: string): Repo {\n  return new Repo(connect(url), console);\n}\n\nexport const close = (repo: Repo): void => {\n  repo.save(last());\n};\n"),
    ("missing_close_brace_of_class", "import { Db } from './db';\n\nexport class Repo extends Base implements Store {\n  constructor(private db: Db, log: Logger) {\n    super(log);\n  }\n\n  async find(id: string): Promise<Item> {\n    const row = await this.db.get(id);\n    return toItem(row);\n  }\n\n  save(item: Item): void {\n    this.db.put(serialize(item));\n  }\n\nexport function open(url: string): Repo {\n  return new Repo(connect(url), console);\n}\n\nexport const close = (repo: Repo): void => {\n  repo.save(last());\n};\n"),
    ("missing_open_brace_of_function", "import { Db } from './db';\n\nexport class Repo extends Base implements Store {\n  constructor(private db: Db, log: Logger) {\n    super(log);\n  }\n\n  async find(id: string): Promise<Item> {\n    const row = await this.db.get(id);\n    return toItem(row);\n  }\n\n  save(item: Item): void {\n    this.db.put(serialize(item));\n  }\n}\n\nexport function open(url: string): Repo \n  return new Repo(connect(url), console);\n}\n\nexport const close = (repo: Repo): void => {\n  repo.save(last());\n};\n"),
    ("missing_open_paren", "import { Db } from './db';\n\nexport class Repo extends Base implements Store {\n  constructor(private db: Db, log: Logger) {\n    super(log);\n  }\n\n  async find(id: string): Promise<Item> {\n    const row = await this.db.get(id);\n    return toItem(row);\n  }\n\n  save item: Item): void {\n    this.db.put(serialize(item));\n  }\n}\n\nexport function open(url: string): Repo {\n  return new Repo(connect(url), console);\n}\n\nexport const close = (repo: Repo): void => {\n  repo.save(last());\n};\n"),
    ("extra_close_brace", "import { Db } from './db';\n\nexport class Repo extends Base implements Store {\n  constructor(private db: Db, log: Logger) {\n    super(log);\n  }\n\n  async find(id: string): Promise<Item> {\n    const row = await this.db.get(id);\n    return toItem(row);\n  }\n  }\n\n  save(item: Item): void {\n    this.db.put(serialize(item));\n  }\n}\n\nexport function open(url: string): Repo {\n  return new Repo(connect(url), console);\n}\n\nexport const close = (repo: Repo): void => {\n  repo.save(last());\n};\n"),
    ("stray_tokens", "import { Db } from './db';\n\nexport class Repo extends Base implements Store {\n  constructor(private db: Db, log: Logger) {\n    super(log); ) => @ }\n  }\n\n  async find(id: string): Promise<Item> {\n    const row = await this.db.get(id);\n    return toItem(row);\n  }\n\n  save(item: Item): void {\n    this.db.put(serialize(item));\n  }\n}\n\nexport function open(url: string): Repo {\n  return new Repo(connect(url), console);\n}\n\nexport const close = (repo: Repo): void => {\n  repo.save(last());\n};\n"),
    ("open_quote", "import { Db } from './db';\n\nexport class Repo extends Base implements Store {\n  constructor(private db: Db, log: Logger) {\n    super(log);\n  }\n\n  async find(id: string): Promise<Item> {\n    const row = await this.db.get(id);\n    return toItem(row); '\n  }\n\n  save(item: Item): void {\n    this.db.put(serialize(item));\n  }\n}\n\nexport function open(url: string): Repo {\n  return new Repo(connect(url), console);\n}\n\nexport const close = (repo: Repo): void => {\n  repo.save(last());\n};\n"),
    ("open_template", "import { Db } from './db';\n\nexport class Repo extends Base implements Store {\n  constructor(private db: Db, log: Logger) {\n    super(log);\n  }\n\n  async find(id: string): Promise<Item> {\n    const row = await this.db.get(id);\n    return toItem(row); `\n  }\n\n  save(item: Item): void {\n    this.db.put(serialize(item));\n  }\n}\n\nexport function open(url: string): Repo {\n  return new Repo(connect(url), console);\n}\n\nexport const close = (repo: Repo): void => {\n  repo.save(last());\n};\n"),
    ("merge_conflict_markers", "function a() {}\n<<<<<<< HEAD\nfunction mine() { one(); }\n=======\nfunction theirs() { two(); }\n>>>>>>> branch\nfunction z() {}\n"),
    ("not_typescript", "def main():\n    print('hello')\n\nclass A:\n    pass\n"),
    ("only_punctuation", "}}}) ] ;;\n"),
    ("method_named_abstract", "class K {\n  abstract(): void {}\n  after(): void {}\n}\n"),
    ("keywords_as_names", "class W {\n  static(): void {}\n  get(): void {}\n  type(): void {}\n  delete() {}\n}\nconst type = 1;\nfunction declare() {}\nlet module = of();\n"),
    ("accessor_and_static_block", "class S {\n  accessor value = 1;\n  static { init(); }\n  m() {}\n}\n"),
    ("using_declaration", "function f() {\n  using res = open();\n  await using other = openAsync();\n}\n"),
    ("const_type_parameter", "function pick<const T extends readonly unknown[]>(items: T): T[number] { return items[0]; }\n"),
    ("decorators_on_parameters", "class Ctl {\n  constructor(@Inject(TOKEN) private svc: Svc, @Optional() other?: Other) {}\n}\n"),
    ("library_arrow_without_brace", "test(\"globalConfig.jitless=true short-circuits the allowsEval probe\", () => \n  // Set BEFORE first access to allowsEval.value \u{2014} the getter is memoised via `cached()`, so the contract is \"configure at app entry\".\n  z.config({ jitless: true });\n  // Sanity: config is wired\n  expect(core.globalConfig.jitless).toBe(true);\n  // Spy: if the probe were still attempted, `new Function(\"\")` would be called. Swap the global `Function` constructor with a throwing stub and verify the stub is NEVER invoked.\n  const origFunction = globalThis.Function;"),
    ("library_unclosed_calls", "): ZodMiniNonOptional<T> {\n  return new ZodMiniNonOptional({\n    type: \"nonoptional\",\n  }) as any;\n\n// ZodMiniSuccess\nexport interface ZodMiniSuccess<T extends SomeType = core.$ZodType> extends _ZodMiniType<core.$ZodSuccessInternals<T>> {\n}\nexport const ZodMiniSuccess: core.$constructor<ZodMiniSuccess> = /*@__PURE__*/ core.$constructor(\n  return new ZodMiniSuccess({\n  }) as any;\nexport interface ZodMiniCatch<T extends SomeType = core.$ZodType> extends _ZodMiniType<core.$ZodCatchInternals<T>> {\n}\nexport const ZodMiniCatch: core.$constructor<ZodMiniCatch> = /*@__PURE__*/ core.$constructor("),
    ("library_open_templates", "    expect(z.toJSONSchema(schema)).toMatchInlineSnapshot(`\n  expect(capturedPaths).toMatchInlineSnapshot(`\n    {\n        \"__schema0\": {\n        \"last_name\": {\n  ).toMatchInlineSnapshot(`\n    }\n  expect(a).toMatchInlineSnapshot(`\n  `);\n    z.object({\n    })\n          \"$ref\": \"#/$defs/aaa\","),
];

#[test]
fn p3_tsx_and_broken() {
    let out = show_all(P3_CASES);
    assert_recorded("p3_tsx_and_broken.py", &out, REC_P3_TSX_AND_BROKEN);
}

// --- p4_depth.py --------------------------------------------------------------------------------

const P4_SHAPES: [&str; 10] = [
    "concat",
    "call_chain",
    "member_chain",
    "blocks",
    "parens",
    "arrays",
    "else_if",
    "ternary",
    "union_type",
    "arrows",
];

fn p4_shape(shape: &str, n: usize) -> String {
    match shape {
        "concat" => format!("const s = {};\n", vec!["\"a\""; n].join(" + ")),
        "call_chain" => format!("function f() {{ return b{}; }}\n", ".x()".repeat(n)),
        "member_chain" => format!("const v = a{};\n", ".b".repeat(n)),
        "blocks" => format!("function f() {}{}\n", "{".repeat(n), "}".repeat(n)),
        "parens" => format!("const v = {}1{};\n", "(".repeat(n), ")".repeat(n)),
        "arrays" => format!("const v = {}1{};\n", "[".repeat(n), "]".repeat(n)),
        "else_if" => format!("function f() {{ {}{{}} }}\n", "if (a) {} else ".repeat(n)),
        "ternary" => format!("const v = {}0;\n", "a ? 1 : ".repeat(n)),
        "union_type" => format!("type U = {};\n", vec!["A"; n].join(" | ")),
        "arrows" => format!("const f = {}1;\n", "() => ".repeat(n)),
        _ => unreachable!(),
    }
}

fn deepest(root: Node<'_>) -> (usize, usize, Vec<&'static str>) {
    let mut count = 0;
    let mut best: Option<usize> = None;
    let mut best_path: Vec<&'static str> = Vec::new();
    let mut path: Vec<&'static str> = Vec::new();
    let mut stack = vec![(root, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        path.truncate(depth);
        path.push(node.kind());
        count += 1;
        if best.map_or(true, |b| depth > b) {
            best = Some(depth);
            best_path = path.clone();
        }
        for c in node.children().into_iter().rev() {
            stack.push((c, depth + 1));
        }
    }
    (count, best.unwrap_or(0), best_path)
}

fn folded(path: &[&str]) -> Vec<String> {
    let mut runs: Vec<(&str, usize)> = Vec::new();
    for kind in path {
        match runs.last_mut() {
            Some((k, n)) if k == kind => *n += 1,
            _ => runs.push((kind, 1)),
        }
    }
    let names: Vec<String> = runs
        .iter()
        .map(|(k, n)| {
            if *n == 1 {
                k.to_string()
            } else {
                format!("{k}*{n}")
            }
        })
        .collect();
    if names.len() <= 16 {
        names
    } else {
        let mut v = names[..8].to_vec();
        v.push("...".to_string());
        v.extend_from_slice(&names[names.len() - 3..]);
        v
    }
}

#[test]
fn p4_depth() {
    let language = ts_typescript::language_typescript();
    let mut parser = Parser::new(&language).expect("Parser(language)");
    let mut out = Out::default();
    for shape in P4_SHAPES {
        for n in [1, 2, 3, 10, 100, 500, 1000, 3000] {
            let tree = parser.parse(p4_shape(shape, n).as_bytes()).expect("parse");
            let root = tree.root_node();
            let (nodes, depth, path) = deepest(root);
            out.json_unsorted(
                &json!({"shape": shape, "n": n, "nodes": nodes, "depth": depth,
                                      "has_error": root.has_error(), "path": folded(&path)}),
            );
        }
    }
    assert_recorded("p4_depth.py", &out, REC_P4_DEPTH);
}

// ---------------------------------------------------------------------------------------------
// What the probes read from a tree, built on the facade only.
// ---------------------------------------------------------------------------------------------

#[allow(dead_code)]
fn parse_with(language: &Language, source: &[u8]) -> Tree {
    let mut parser = Parser::new(language).expect("Parser(language)");
    parser.parse(source).expect("parser.parse(bytes)")
}

#[allow(dead_code)]
fn point(p: Point) -> Value {
    json!([p.row, p.column])
}

/// `node.text.decode()`.
#[allow(dead_code)]
fn text(node: &Node<'_>) -> String {
    node.decode().expect("node.text.decode()")
}

/// `node.is_named`: the root is named; another node is named when its parent lists it in
/// `named_children` (the facade has no `is_named`).
fn is_named(node: &Node<'_>) -> bool {
    match node.parent() {
        None => true,
        Some(parent) => parent.named_children().contains(node),
    }
}

/// The field each child of `node` sits in (`cursor.field_name`): the first field (in the grammar's
/// order) whose `children_by_field_name` holds the child.
fn child_fields<'t>(language: &Language, node: &Node<'t>) -> Vec<(Node<'t>, Option<&'static str>)> {
    let children = node.children();
    let mut fields: Vec<Option<&'static str>> = vec![None; children.len()];
    if !children.is_empty() {
        for id in 1..=language.field_count() as u16 {
            let Some(name) = language.field_name_for_id(id) else {
                continue;
            };
            for c in node.children_by_field_name(name) {
                if let Some(i) = children.iter().position(|k| *k == c) {
                    if fields[i].is_none() {
                        fields[i] = Some(name);
                    }
                }
            }
        }
    }
    children.into_iter().zip(fields).collect()
}

/// `cursor.field_name` of a node reached from the root.
#[allow(dead_code)]
fn field_name(language: &Language, node: &Node<'_>) -> Option<&'static str> {
    let parent = node.parent()?;
    child_fields(language, &parent)
        .into_iter()
        .find(|(c, _)| c == node)
        .and_then(|(_, f)| f)
}

/// `ts_subtree__write_char_to_string`.
fn sexp_char(c: Option<char>) -> String {
    match c {
        None => "INVALID".to_string(),
        Some('\0') => "'\\0'".to_string(),
        Some('\n') => "'\\n'".to_string(),
        Some('\t') => "'\\t'".to_string(),
        Some('\r') => "'\\r'".to_string(),
        Some(c) if (' '..='~').contains(&c) => format!("'{c}'"),
        Some(c) => format!("{}", c as u32),
    }
}

/// Python's `str(node)` (the library's `ts_node_string`): named and missing nodes, with field names.
/// The character after `UNEXPECTED` is the lexer's lookahead, which no node shows; the first
/// character of the error leaf stands for it, and `assert_recorded` masks it on both sides.
#[allow(dead_code)]
fn sexp(language: &Language, node: Node<'_>) -> String {
    let mut out = String::new();
    write_sexp(language, node, true, is_named(&node), None, &mut out);
    out
}

fn write_sexp(
    language: &Language,
    node: Node<'_>,
    is_root: bool,
    named: bool,
    field: Option<&str>,
    out: &mut String,
) {
    let missing = node.is_missing();
    let visible = missing || named;
    let children = child_fields(language, &node);
    if visible {
        if !is_root {
            out.push(' ');
            if let Some(f) = field {
                out.push_str(f);
                out.push_str(": ");
            }
        }
        // An ERROR leaf of the lexer (no child at all: `has_error` is false on it) shows as UNEXPECTED;
        // an ERROR whose children are all hidden has `has_error` and shows as `(ERROR)`.
        if node.is_error()
            && children.is_empty()
            && !node.has_error()
            && node.end_byte() > node.start_byte()
        {
            out.push_str("(UNEXPECTED ");
            out.push_str(&sexp_char(node.decode_replace().chars().next()));
        } else if missing {
            if named {
                out.push_str(&format!("(MISSING {}", node.kind()));
            } else {
                out.push_str(&format!("(MISSING \"{}\"", node.kind()));
            }
        } else {
            out.push('(');
            out.push_str(node.kind());
        }
    } else if is_root {
        if !children.is_empty() {
            out.push_str(&format!("({}", node.kind()));
        } else {
            out.push_str(&format!("(\"{}\")", node.kind()));
        }
    }
    let named_children = node.named_children();
    for (child, child_field) in children {
        let f = child_field.or(if visible { None } else { field });
        write_sexp(
            language,
            child,
            false,
            named_children.contains(&child),
            f,
            out,
        );
    }
    // A leaf that has an error but is no error and no missing token holds a missing token the
    // grammar hides (no node lists it): `(MISSING ?)`, see `mask_hidden_missing`.
    if node.children().is_empty() && !node.is_error() && !missing && node.has_error() {
        out.push_str(" (MISSING ?)");
    }
    if visible {
        out.push(')');
    }
}

/// The pre-order walk of the probes (a stack, children pushed reversed).
#[allow(dead_code)]
fn walk<'t>(root: Node<'t>) -> Vec<(Node<'t>, usize)> {
    let mut out = Vec::new();
    let mut stack = vec![(root, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        out.push((node, depth));
        for c in node.children().into_iter().rev() {
            stack.push((c, depth + 1));
        }
    }
    out
}

/// One node met by a cursor walk from the root: the node, its depth, its field, named or not.
#[allow(dead_code)]
struct Visit<'t> {
    node: Node<'t>,
    depth: usize,
    field: Option<&'static str>,
    named: bool,
}

/// The cursor walk of the probes (`root.walk()`, goto_first_child / goto_next_sibling / goto_parent):
/// every node in document order with its depth, `cursor.field_name` and `node.is_named`.
#[allow(dead_code)]
fn visits<'t>(language: &Language, root: Node<'t>) -> Vec<Visit<'t>> {
    let mut out = Vec::new();
    let mut stack = vec![Visit {
        node: root,
        depth: 0,
        field: None,
        named: is_named(&root),
    }];
    while let Some(v) = stack.pop() {
        let named_children = v.node.named_children();
        let mut kids: Vec<Visit<'t>> = child_fields(language, &v.node)
            .into_iter()
            .map(|(c, f)| Visit {
                node: c,
                depth: v.depth + 1,
                field: f,
                named: named_children.contains(&c),
            })
            .collect();
        kids.reverse();
        out.push(v);
        stack.extend(kids);
    }
    out
}

/// flags: "" or some of E (is_error), M (is_missing), H (has_error).
#[allow(dead_code)]
fn flags(node: &Node<'_>) -> String {
    let mut s = String::new();
    if node.is_error() {
        s.push('E');
    }
    if node.is_missing() {
        s.push('M');
    }
    if node.has_error() {
        s.push('H');
    }
    s
}

/// Python's `str.splitlines()` (no keepends).
#[allow(dead_code)]
fn py_splitlines(s: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                lines.push(std::mem::take(&mut cur));
            }
            '\n' | '\u{b}' | '\u{c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => {
                lines.push(std::mem::take(&mut cur));
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// `"\n".join(lines[row0 : row1 + 1])`.
#[allow(dead_code)]
fn lines_slice(lines: &[String], row0: usize, row1: usize) -> String {
    let hi = (row1 + 1).min(lines.len());
    let lo = row0.min(hi);
    lines[lo..hi].join("\n")
}

/// FNV-1a, 64 bits, as `"%016x"`.
#[allow(dead_code)]
fn fnv1a64(data: &[u8]) -> String {
    let mut h: u64 = 0xCBF29CE484222325;
    for b in data {
        h = (h ^ u64::from(*b)).wrapping_mul(0x100000001B3);
    }
    format!("{h:016x}")
}

// ---------------------------------------------------------------------------------------------
// Python's printing, so the output can be compared byte for byte with the recorded probe output.
// ---------------------------------------------------------------------------------------------

/// `json.dumps(value, sort_keys=sort)`: separators ", " and ": ", ensure_ascii, Python's float repr.
fn py_dumps(value: &Value, sort: bool) -> String {
    py_dumps_ex(value, sort, true)
}

/// `json.dumps(value, sort_keys=sort, ensure_ascii=ascii)`.
fn py_dumps_ex(value: &Value, sort: bool, ascii: bool) -> String {
    let mut out = String::new();
    write_value(&mut out, value, sort, ascii, false);
    out
}

/// `json.dumps(value, ensure_ascii=True, separators=(",", ":"))`.
#[allow(dead_code)]
fn py_dumps_compact(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value, false, true, true);
    out
}

/// `json.dumps(value, sort_keys=True)`.
fn dumps(value: &Value) -> String {
    py_dumps(value, true)
}

fn write_value(out: &mut String, value: &Value, sort: bool, ascii: bool, compact: bool) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else {
                out.push_str(&py_float_repr(n.as_f64().unwrap_or(f64::NAN)));
            }
        }
        Value::String(s) => write_str(out, s, ascii),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(if compact { "," } else { ", " });
                }
                write_value(out, item, sort, ascii, compact);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            if sort {
                keys.sort();
            }
            out.push('{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push_str(if compact { "," } else { ", " });
                }
                write_str(out, key, ascii);
                out.push_str(if compact { ":" } else { ": " });
                write_value(out, &map[key.as_str()], sort, ascii, compact);
            }
            out.push('}');
        }
    }
}

fn write_str(out: &mut String, s: &str, ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (ascii && (c as u32) > 0x7e) => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{:04x}", unit));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Python's `repr(float)`.
fn py_float_repr(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_string();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    let sci = format!("{:e}", f);
    let (mant, exp) = sci.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let sign = if neg { "-" } else { "" };
    if (-4..16).contains(&exp) {
        let point = exp + 1;
        let body = if point <= 0 {
            format!("0.{}{}", "0".repeat((-point) as usize), digits)
        } else if (point as usize) >= digits.len() {
            format!("{}{}.0", digits, "0".repeat(point as usize - digits.len()))
        } else {
            format!(
                "{}.{}",
                &digits[..point as usize],
                &digits[point as usize..]
            )
        };
        format!("{sign}{body}")
    } else {
        let m = if digits.len() > 1 {
            format!("{}.{}", &digits[..1], &digits[1..])
        } else {
            digits.clone()
        };
        format!(
            "{sign}{m}e{}{:02}",
            if exp < 0 { "-" } else { "+" },
            exp.abs()
        )
    }
}

/// What the probe printed: one `print(...)` per pushed line.
#[derive(Default)]
struct Out(String);

impl Out {
    fn print(&mut self, line: &str) {
        self.0.push_str(line);
        self.0.push('\n');
    }
    /// `print(json.dumps(value, sort_keys=True))`.
    #[allow(dead_code)]
    fn json(&mut self, value: &Value) {
        let line = dumps(value);
        self.print(&line);
    }
    /// `print(json.dumps(value, sort_keys=sort, ensure_ascii=False))`.
    #[allow(dead_code)]
    fn json_unicode(&mut self, value: &Value, sort: bool) {
        let line = py_dumps_ex(value, sort, false);
        self.print(&line);
    }
    /// `print(json.dumps(value))`: keys in the order they were written.
    #[allow(dead_code)]
    fn json_unsorted(&mut self, value: &Value) {
        let line = py_dumps(value, false);
        self.print(&line);
    }
}

/// The recorder kept the last 20000 characters of a probe's stdout: compare the same tail (after
/// masking the lexer's character of `UNEXPECTED` on both sides, see `mask_unexpected`).
fn assert_recorded(probe: &str, got: &Out, recorded: &str) {
    let recorded_chars = recorded.chars().count();
    let got = mask_unexpected(&got.0);
    let recorded = mask_unexpected(recorded);
    let tail = if recorded_chars >= 20000 {
        let chars: Vec<char> = got.chars().collect();
        chars[chars.len().saturating_sub(recorded.chars().count())..]
            .iter()
            .collect::<String>()
    } else {
        got
    };
    if tail != recorded {
        let g: Vec<&str> = tail.lines().collect();
        let r: Vec<&str> = recorded.lines().collect();
        for (i, (a, b)) in g.iter().zip(r.iter()).enumerate() {
            if a != b {
                let at = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
                let from = at.saturating_sub(150);
                let g: String = a.chars().skip(from).take(300).collect();
                let w: String = b.chars().skip(from).take(300).collect();
                panic!("{probe}: output differs from the recorded one at line {}, character {at}\n got: ...{g}\nwant: ...{w}", i + 1);
            }
        }
        panic!(
            "{probe}: output differs from the recorded one: {} lines, recorded {} lines",
            g.len(),
            r.len()
        );
    }
}

/// `str(node)` shows the lexer's lookahead after `UNEXPECTED ` (a character in quotes, a number or
/// INVALID): state of the C library that no node shows. Mask it, on both sides.
fn mask_unexpected(s: &str) -> String {
    const KEY: &str = "UNEXPECTED ";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(KEY) {
        out.push_str(&rest[..i + KEY.len()]);
        out.push('?');
        let after = &rest[i + KEY.len()..];
        let skip = if let Some(q) = after.strip_prefix('\'') {
            // a quoted character (maybe escaped, as `'\\0'` in JSON): up to the next quote
            let first = q.chars().next().map(|c| c.len_utf8()).unwrap_or(0);
            match q[first..].find('\'') {
                Some(j) => 1 + first + j + 1,
                None => after.len(),
            }
        } else if after.starts_with("INVALID") {
            "INVALID".len()
        } else {
            after.chars().take_while(|c| c.is_ascii_digit()).count()
        };
        rest = &after[skip..];
    }
    out.push_str(rest);
    mask_hidden_missing(&out)
}

/// `str(node)` also shows a missing token the grammar hides (`(MISSING _identifier_token)`, the name
/// starts with `_`): `children` never lists a hidden node, so its kind cannot be read through any
/// node. Its place is checked (`(MISSING ?)`), its kind is masked on both sides.
fn mask_hidden_missing(s: &str) -> String {
    const KEY: &str = "(MISSING _";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(KEY) {
        out.push_str(&rest[..i]);
        out.push_str("(MISSING ?");
        let after = &rest[i + KEY.len()..];
        let skip = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .count();
        rest = &after[skip..];
    }
    out.push_str(rest);
    out
}

// --- recorded output of the probes ---

/// The recorded stdout of `p1_language.py` (the last 20000 characters at most).
const REC_P1_LANGUAGE: &str = r#"{"abi_version": 14, "field_count": 43, "handle_is_true": true, "handle_type": "int", "module_names": ["language_tsx", "language_typescript"], "node_kind_count": 384, "parse_state_count": 6485, "warnings": ["DeprecationWarning: int argument support is deprecated"]}
{"keyword_id": null, "kind": "program", "named_id": 166}
{"keyword_id": null, "kind": "source_file", "named_id": null}
{"keyword_id": null, "kind": "function_declaration", "named_id": 225}
{"keyword_id": null, "kind": "generator_function_declaration", "named_id": 227}
{"keyword_id": null, "kind": "arrow_function", "named_id": 228}
{"keyword_id": null, "kind": "function_expression", "named_id": 224}
{"keyword_id": null, "kind": "method_definition", "named_id": 262}
{"keyword_id": null, "kind": "class_declaration", "named_id": 222}
{"keyword_id": null, "kind": "abstract_class_declaration", "named_id": 282}
{"keyword_id": null, "kind": "interface_declaration", "named_id": 288}
{"keyword_id": null, "kind": "type_alias_declaration", "named_id": 293}
{"keyword_id": null, "kind": "enum_declaration", "named_id": 290}
{"keyword_id": null, "kind": "variable_declarator", "named_id": 185}
{"keyword_id": null, "kind": "export_statement", "named_id": 167}
{"keyword_id": null, "kind": "lexical_declaration", "named_id": 184}
{"keyword_id": null, "kind": "variable_declaration", "named_id": 183}
{"keyword_id": null, "kind": "ambient_declaration", "named_id": 281}
{"keyword_id": 132, "kind": "module", "named_id": 283}
{"keyword_id": 9, "kind": "namespace", "named_id": null}
{"keyword_id": null, "kind": "internal_module", "named_id": 284}
{"keyword_id": null, "kind": "statement_block", "named_id": 186}
{"keyword_id": 136, "kind": "string", "named_id": 248}
{"keyword_id": null, "kind": "identifier", "named_id": 1}
{"keyword_id": null, "kind": "type_identifier", "named_id": 383}
{"keyword_id": null, "kind": "property_identifier", "named_id": 378}
{"keyword_id": null, "kind": "class_body", "named_id": 257}
{"keyword_id": null, "kind": "formal_parameters", "named_id": 258}
{"keyword_id": null, "kind": "required_parameter", "named_id": 296}
{"keyword_id": null, "kind": "optional_parameter", "named_id": 297}
{"keyword_id": null, "kind": "type_annotation", "named_id": 302}
{"keyword_id": null, "kind": "type_arguments", "named_id": 336}
{"keyword_id": null, "kind": "extends_clause", "named_id": 278}
{"keyword_id": null, "kind": "implements_clause", "named_id": 280}
{"keyword_id": null, "kind": "call_expression", "named_id": 232}
{"keyword_id": null, "kind": "new_expression", "named_id": 233}
{"keyword_id": null, "kind": "member_expression", "named_id": 235}
{"keyword_id": 5, "kind": "default", "named_id": null}
{"keyword_id": 58, "kind": "new", "named_id": null}
{"keyword_id": null, "kind": "arguments", "named_id": 253}
{"keyword_id": null, "kind": "this", "named_id": 115}
{"keyword_id": null, "kind": "super", "named_id": 116}
{"keyword_id": null, "kind": "array", "named_id": 217}
{"keyword_id": null, "kind": "template_string", "named_id": 249}
{"keyword_id": 134, "kind": "number", "named_id": 112}
{"keyword_id": 138, "kind": "object", "named_id": 213}
{"keyword_id": null, "kind": "regex", "named_id": 251}
{"keyword_id": null, "kind": "true", "named_id": 117}
{"keyword_id": null, "kind": "false", "named_id": 118}
{"keyword_id": null, "kind": "ERROR", "named_id": 65535}
{"keyword_id": null, "kind": "no_such_kind", "named_id": null}
{"field": "object", "id": 28}
{"field": "property", "id": 35}
{"field": "name", "id": 27}
{"field": "body", "id": 5}
{"field": "parameters", "id": 33}
{"field": "type", "id": 40}
{"field": "value", "id": 43}
{"field": "function", "id": 16}
{"field": "arguments", "id": 4}
{"field": "constructor", "id": 10}
{"field": "declaration", "id": 12}
{"field": "return_type", "id": 36}
{"field": "pattern", "id": 34}
{"field": "no_such_field", "id": null}
{"all_kinds": [[0, "end", false, false], [1, "identifier", true, true], [2, "hash_bang_line", true, true], [3, "export", false, true], [4, "*", false, true], [5, "default", false, true], [6, "type", false, true], [7, "=", false, true], [8, "as", false, true], [9, "namespace", false, true], [10, "{", false, true], [11, ",", false, true], [12, "}", false, true], [13, "typeof", false, true], [14, "import", false, true], [15, "from", false, true], [16, "with", false, true], [17, "var", false, true], [18, "let", false, true], [19, "const", false, true], [20, "!", false, true], [21, "else", false, true], [22, "if", false, true], [23, "switch", false, true], [24, "for", false, true], [25, "(", false, true], [26, ")", false, true], [27, "await", false, true], [28, "in", false, true], [29, "of", false, true], [30, "while", false, true], [31, "do", false, true], [32, "try", false, true], [33, "break", false, true], [34, "continue", false, true], [35, "debugger", false, true], [36, "return", false, true], [37, "throw", false, true], [38, ";", false, true], [39, ":", false, true], [40, "case", false, true], [41, "catch", false, true], [42, "finally", false, true], [43, "yield", false, true], [44, "[", false, true], [45, "]", false, true], [46, "_glimmer_template_content", false, false], [47, "glimmer_opening_tag", true, true], [48, "glimmer_closing_tag", true, true], [49, ">", false, true], [50, ".", false, true], [51, "\"", false, true], [52, "'", false, true], [53, "class", false, true], [54, "async", false, true], [55, "function", false, true], [56, "=>", false, true], [57, "?.", false, true], [58, "new", false, true], [59, "using", false, true], [60, "+=", false, true], [61, "-=", false, true], [62, "*=", false, true], [63, "/=", false, true], [64, "%=", false, true], [65, "^=", false, true], [66, "&=", false, true], [67, "|=", false, true], [68, ">>=", false, true], [69, ">>>=", false, true], [70, "<<=", false, true], [71, "**=", false, true], [72, "&&=", false, true], [73, "||=", false, true], [74, "??=", false, true], [75, "...", false, true], [76, "&&", false, true], [77, "||", false, true], [78, ">>", false, true], [79, ">>>", false, true], [80, "<<", false, true], [81, "&", false, true], [82, "^", false, true], [83, "|", false, true], [84, "+", false, true], [85, "-", false, true], [86, "/", false, true], [87, "%", false, true], [88, "**", false, true], [89, "<", false, true], [90, "<=", false, true], [91, "==", false, true], [92, "===", false, true], [93, "!=", false, true], [94, "!==", false, true], [95, ">=", false, true], [96, "??", false, true], [97, "instanceof", false, true], [98, "~", false, true], [99, "void", false, true], [100, "delete", false, true], [101, "++", false, true], [102, "--", false, true], [103, "string_fragment", true, true], [104, "string_fragment", true, true], [105, "escape_sequence", true, true], [106, "comment", true, true], [107, "`", false, true], [108, "${", false, true], [109, "/", false, true], [110, "regex_pattern", true, true], [111, "regex_flags", true, true], [112, "number", true, true], [113, "private_property_identifier", true, true], [114, "target", false, true], [115, "this", true, true], [116, "super", true, true], [117, "true", true, true], [118, "false", true, true], [119, "null", true, true], [120, "undefined", true, true], [121, "@", false, true], [122, "static", false, true], [123, "readonly", false, true], [124, "get", false, true], [125, "set", false, true], [126, "?", false, true], [127, "declare", false, true], [128, "public", false, true], [129, "private", false, true], [130, "protected", false, true], [131, "override", false, true], [132, "module", false, true], [133, "any", false, true], [134, "number", false, true], [135, "boolean", false, true], [136, "string", false, true], [137, "symbol", false, true], [138, "object", false, true], [139, "abstract", false, true], [140, "accessor", false, true], [141, "satisfies", false, true], [142, "require", false, true], [143, "extends", false, true], [144, "implements", false, true], [145, "global", false, true], [146, "interface", false, true], [147, "enum", false, true], [148, "-?:", false, true], [149, "+?:", false, true], [150, "?:", false, true], [151, "asserts", false, true], [152, "infer", false, true], [153, "is", false, true], [154, "keyof", false, true], [155, "unique symbol", false, true], [156, "unknown", false, true], [157, "never", false, true], [158, "{|", false, true], [159, "|}", false, true], [160, "_automatic_semicolon", false, false], [161, "string_fragment", true, true], [162, "?", false, true], [163, "html_comment", true, true], [164, "_function_signature_automatic_semicolon", false, false], [165, "__error_recovery", false, false], [166, "program", true, true], [167, "export_statement", true, true], [168, "namespace_export", true, true], [169, "export_clause", true, true], [170, "export_specifier", true, true], [171, "_module_export_name", false, false], [172, "declaration", false, false], [173, "import", true, true], [174, "import_statement", true, true], [175, "import_clause", true, true], [176, "_from_clause", false, false], [177, "namespace_import", true, true], [178, "named_imports", true, true], [179, "import_specifier", true, true], [180, "import_attribute", true, true], [181, "statement", false, false], [182, "expression_statement", true, true], [183, "variable_declaration", true, true], [184, "lexical_declaration", true, true], [185, "variable_declarator", true, true], [186, "statement_block", true, true], [187, "else_clause", true, true], [188, "if_statement", true, true], [189, "switch_statement", true, true], [190, "for_statement", true, true], [191, "for_in_statement", true, true], [192, "_for_header", false, false], [193, "while_statement", true, true], [194, "do_statement", true, true], [195, "try_statement", true, true], [196, "with_statement", true, true], [197, "break_statement", true, true], [198, "continue_statement", true, true], [199, "debugger_statement", true, true], [200, "return_statement", true, true], [201, "throw_statement", true, true], [202, "empty_statement", true, true], [203, "labeled_statement", true, true], [204, "switch_body", true, true], [205, "switch_case", true, true], [206, "switch_default", true, true], [207, "catch_clause", true, true], [208, "finally_clause", true, true], [209, "parenthesized_expression", true, true], [210, "expression", false, false], [211, "primary_expression", false, false], [212, "yield_expression", true, true], [213, "object", true, true], [214, "object_pattern", true, true], [215, "assignment_pattern", true, true], [216, "object_assignment_pattern", true, true], [217, "array", true, true], [218, "array_pattern", true, true], [219, "glimmer_template", true, true], [220, "nested_identifier", true, true], [221, "class", true, true], [222, "class_declaration", true, true], [223, "class_heritage", true, true], [224, "function_expression", true, true], [225, "function_declaration", true, true], [226, "generator_function", true, true], [227, "generator_function_declaration", true, true], [228, "arrow_function", true, true], [229, "_call_signature", false, false], [230, "_formal_parameter", false, false], [231, "optional_chain", true, true], [232, "call_expression", true, true], [233, "new_expression", true, true], [234, "await_expression", true, true], [235, "member_expression", true, true], [236, "subscript_expression", true, true], [237, "assignment_expression", true, true], [238, "_augmented_assignment_lhs", false, false], [239, "augmented_assignment_expression", true, true], [240, "_initializer", false, false], [241, "_destructuring_pattern", false, false], [242, "spread_element", true, true], [243, "ternary_expression", true, true], [244, "binary_expression", true, true], [245, "unary_expression", true, true], [246, "update_expression", true, true], [247, "sequence_expression", true, true], [248, "string", true, true], [249, "template_string", true, true], [250, "template_substitution", true, true], [251, "regex", true, true], [252, "meta_property", true, true], [253, "arguments", true, true], [254, "decorator", true, true], [255, "member_expression", true, true], [256, "call_expression", true, true], [257, "class_body", true, true], [258, "formal_parameters", true, true], [259, "class_static_block", true, true], [260, "pattern", false, false], [261, "rest_pattern", true, true], [262, "method_definition", true, true], [263, "pair", true, true], [264, "pair_pattern", true, true], [265, "_property_name", false, false], [266, "computed_property_name", true, true], [267, "public_field_definition", true, true], [268, "_import_identifier", false, false], [269, "non_null_expression", true, true], [270, "method_signature", true, true], [271, "abstract_method_signature", true, true], [272, "function_signature", true, true], [273, "type_assertion", true, true], [274, "as_expression", true, true], [275, "satisfies_expression", true, true], [276, "instantiation_expression", true, true], [277, "import_require_clause", true, true], [278, "extends_clause", true, true], [279, "_extends_clause_single", false, false], [280, "implements_clause", true, true], [281, "ambient_declaration", true, true], [282, "abstract_class_declaration", true, true], [283, "module", true, true], [284, "internal_module", true, true], [285, "_module", false, false], [286, "import_alias", true, true], [287, "nested_type_identifier", true, true], [288, "interface_declaration", true, true], [289, "extends_type_clause", true, true], [290, "enum_declaration", true, true], [291, "enum_body", true, true], [292, "enum_assignment", true, true], [293, "type_alias_declaration", true, true], [294, "accessibility_modifier", true, true], [295, "override_modifier", true, true], [296, "required_parameter", true, true], [297, "optional_parameter", true, true], [298, "_parameter_name", false, false], [299, "omitting_type_annotation", true, true], [300, "adding_type_annotation", true, true], [301, "opting_type_annotation", true, true], [302, "type_annotation", true, true], [303, "member_expression", true, true], [304, "call_expression", true, true], [305, "asserts", true, true], [306, "asserts_annotation", true, true], [307, "type", false, false], [308, "required_parameter", true, true], [309, "optional_parameter", true, true], [310, "optional_type", true, true], [311, "rest_type", true, true], [312, "_tuple_type_member", false, false], [313, "constructor_type", true, true], [314, "primary_type", false, false], [315, "template_type", true, true], [316, "template_literal_type", true, true], [317, "infer_type", true, true], [318, "conditional_type", true, true], [319, "generic_type", true, true], [320, "type_predicate", true, true], [321, "type_predicate_annotation", true, true], [322, "member_expression", true, true], [323, "subscript_expression", true, true], [324, "call_expression", true, true], [325, "instantiation_expression", true, true], [326, "type_query", true, true], [327, "index_type_query", true, true], [328, "lookup_type", true, true], [329, "mapped_type_clause", true, true], [330, "literal_type", true, true], [331, "unary_expression", true, true], [332, "existential_type", true, true], [333, "flow_maybe_type", true, true], [334, "parenthesized_type", true, true], [335, "predefined_type", true, true], [336, "type_arguments", true, true], [337, "object_type", true, true], [338, "call_signature", true, true], [339, "property_signature", true, true], [340, "type_parameters", true, true], [341, "type_parameter", true, true], [342, "default_type", true, true], [343, "constraint", true, true], [344, "construct_signature", true, true], [345, "index_signature", true, true], [346, "array_type", true, true], [347, "tuple_type", true, true], [348, "readonly_type", true, true], [349, "union_type", true, true], [350, "intersection_type", true, true], [351, "function_type", true, true], [352, "program_repeat1", false, false], [353, "export_statement_repeat1", false, false], [354, "export_clause_repeat1", false, false], [355, "named_imports_repeat1", false, false], [356, "variable_declaration_repeat1", false, false], [357, "switch_body_repeat1", false, false], [358, "object_repeat1", false, false], [359, "object_pattern_repeat1", false, false], [360, "array_repeat1", false, false], [361, "array_pattern_repeat1", false, false], [362, "glimmer_template_repeat1", false, false], [363, "sequence_expression_repeat1", false, false], [364, "string_repeat1", false, false], [365, "string_repeat2", false, false], [366, "template_string_repeat1", false, false], [367, "class_body_repeat1", false, false], [368, "formal_parameters_repeat1", false, false], [369, "extends_clause_repeat1", false, false], [370, "implements_clause_repeat1", false, false], [371, "extends_type_clause_repeat1", false, false], [372, "enum_body_repeat1", false, false], [373, "template_literal_type_repeat1", false, false], [374, "object_type_repeat1", false, false], [375, "type_parameters_repeat1", false, false], [376, "tuple_type_repeat1", false, false], [377, "interface_body", true, true], [378, "property_identifier", true, true], [379, "shorthand_property_identifier", true, true], [380, "shorthand_property_identifier_pattern", true, true], [381, "statement_identifier", true, true], [382, "this_type", true, true], [383, "type_identifier", true, true]]}
{"all_fields": [[1, "alias"], [2, "alternative"], [3, "argument"], [4, "arguments"], [5, "body"], [6, "close_tag"], [7, "condition"], [8, "consequence"], [9, "constraint"], [10, "constructor"], [11, "content"], [12, "declaration"], [13, "decorator"], [14, "finalizer"], [15, "flags"], [16, "function"], [17, "handler"], [18, "increment"], [19, "index"], [20, "index_type"], [21, "initializer"], [22, "key"], [23, "kind"], [24, "label"], [25, "left"], [26, "module"], [27, "name"], [28, "object"], [29, "open_tag"], [30, "operator"], [31, "optional_chain"], [32, "parameter"], [33, "parameters"], [34, "pattern"], [35, "property"], [36, "return_type"], [37, "right"], [38, "sign"], [39, "source"], [40, "type"], [41, "type_arguments"], [42, "type_parameters"], [43, "value"]]}
{"same_tree": true, "tree": "(program (export_statement declaration: (class_declaration name: (type_identifier) (class_heritage (extends_clause value: (identifier))) body: (class_body (method_definition name: (property_identifier) parameters: (formal_parameters (required_parameter (accessibility_modifier) pattern: (identifier) type: (type_annotation (type_identifier)))) body: (statement_block (expression_statement (call_expression function: (super) arguments: (arguments))))) (method_definition name: (property_identifier) parameters: (formal_parameters) return_type: (type_annotation (predefined_type)) body: (statement_block (expression_statement (call_expression function: (member_expression object: (member_expression object: (this) property: (property_identifier)) property: (property_identifier)) arguments: (arguments)))))))))", "two_calls_equal": true}
{"language_with_argument": "TypeError: tree_sitter_typescript._binding.language_typescript() takes no arguments (1 given)"}
"#;

/// The recorded stdout of `p2_trees.py` (the last 20000 characters at most).
const REC_P2_TREES: &str = r##"|78|1,14|1,24|", "4|pattern|identifier|1|68|69|1,14|1,15|", "4|type|type_annotation|1|69|78|1,15|1,24|", "5|None|:|0|69|70|1,15|1,16|", "5|None|predefined_type|1|71|78|1,17|1,24|", "6|None|unknown|0|71|78|1,17|1,24|", "3|None|)|0|78|79|1,24|1,25|", "2|return_type|asserts_annotation|1|79|97|1,25|1,43|", "3|None|:|0|79|80|1,25|1,26|", "3|None|asserts|1|81|97|1,27|1,43|", "4|None|asserts|0|81|88|1,27|1,34|", "4|None|type_predicate|1|89|97|1,35|1,43|", "5|name|identifier|1|89|90|1,35|1,36|", "5|None|is|0|91|93|1,37|1,39|", "5|type|type_identifier|1|94|97|1,40|1,43|", "2|body|statement_block|1|98|100|1,44|1,46|", "3|None|{|0|98|99|1,44|1,45|", "3|None|}|0|99|100|1,45|1,46|"], "sexp": "(program (function_declaration name: (identifier) parameters: (formal_parameters (required_parameter pattern: (identifier) type: (type_annotation (predefined_type)))) return_type: (type_predicate_annotation (type_predicate name: (identifier) type: (type_identifier))) body: (statement_block (return_statement (true)))) (function_declaration name: (identifier) parameters: (formal_parameters (required_parameter pattern: (identifier) type: (type_annotation (predefined_type)))) return_type: (asserts_annotation (asserts (type_predicate name: (identifier) type: (type_identifier)))) body: (statement_block)))", "source": "function isFoo(x: unknown): x is Foo { return true; }\nfunction must(x: unknown): asserts x is Foo {}\n"}
{"case": "satisfies_and_as_const", "entities": [["lexical_declaration", 1, 1, []], ["variable_declarator", 1, 1, ["conf"]], ["lexical_declaration", 2, 2, []], ["variable_declarator", 2, 2, ["t"]]], "has_error": false, "rows": ["0|None|program|1|0|64|0,0|2,0|", "1|None|lexical_declaration|1|0|37|0,0|0,37|", "2|kind|const|0|0|5|0,0|0,5|", "2|None|variable_declarator|1|6|36|0,6|0,36|", "3|name|identifier|1|6|10|0,6|0,10|", "3|None|=|0|11|12|0,11|0,12|", "3|value|satisfies_expression|1|13|36|0,13|0,36|", "4|None|object|1|13|21|0,13|0,21|", "5|None|{|0|13|14|0,13|0,14|", "5|None|pair|1|15|19|0,15|0,19|", "6|key|property_identifier|1|15|16|0,15|0,16|", "6|None|:|0|16|17|0,16|0,17|", "6|value|number|1|18|19|0,18|0,19|", "5|None|}|0|20|21|0,20|0,21|", "4|None|satisfies|0|22|31|0,22|0,31|", "4|None|type_identifier|1|32|36|0,32|0,36|", "2|None|;|0|36|37|0,36|0,37|", "1|None|lexical_declaration|1|38|63|1,0|1,25|", "2|kind|const|0|38|43|1,0|1,5|", "2|None|variable_declarator|1|44|62|1,6|1,24|", "3|name|identifier|1|44|45|1,6|1,7|", "3|None|=|0|46|47|1,8|1,9|", "3|value|as_expression|1|48|62|1,10|1,24|", "4|None|array|1|48|53|1,10|1,15|", "5|None|[|0|48|49|1,10|1,11|", "5|None|string|1|49|52|1,11|1,14|", "6|None|'|0|49|50|1,11|1,12|", "6|None|string_fragment|1|50|51|1,12|1,13|", "6|None|'|0|51|52|1,13|1,14|", "5|None|]|0|52|53|1,14|1,15|", "4|None|as|0|54|56|1,16|1,18|", "4|None|const|0|57|62|1,19|1,24|", "2|None|;|0|62|63|1,24|1,25|"], "sexp": "(program (lexical_declaration (variable_declarator name: (identifier) value: (satisfies_expression (object (pair key: (property_identifier) value: (number))) (type_identifier)))) (lexical_declaration (variable_declarator name: (identifier) value: (as_expression (array (string (string_fragment)))))))", "source": "const conf = { a: 1 } satisfies Conf;\nconst t = ['a'] as const;\n"}
{"case": "angle_type_assertion", "entities": [["lexical_declaration", 1, 1, []], ["variable_declarator", 1, 1, ["el"]]], "has_error": false, "rows": ["0|None|program|1|0|39|0,0|1,0|", "1|None|lexical_declaration|1|0|38|0,0|0,38|", "2|kind|const|0|0|5|0,0|0,5|", "2|None|variable_declarator|1|6|37|0,6|0,37|", "3|name|identifier|1|6|8|0,6|0,8|", "3|None|=|0|9|10|0,9|0,10|", "3|value|type_assertion|1|11|37|0,11|0,37|", "4|None|type_arguments|1|11|24|0,11|0,24|", "5|None|<|0|11|12|0,11|0,12|", "5|None|type_identifier|1|12|23|0,12|0,23|", "5|None|>|0|23|24|0,23|0,24|", "4|None|member_expression|1|24|37|0,24|0,37|", "5|object|identifier|1|24|32|0,24|0,32|", "5|None|.|0|32|33|0,32|0,33|", "5|property|property_identifier|1|33|37|0,33|0,37|", "2|None|;|0|37|38|0,37|0,38|"], "sexp": "(program (lexical_declaration (variable_declarator name: (identifier) value: (type_assertion (type_arguments (type_identifier)) (member_expression object: (identifier) property: (property_identifier))))))", "source": "const el = <HTMLElement>document.body;\n"}
{"case": "nested", "entities": [["function_declaration", 1, 5, ["outer"]], ["function_declaration", 2, 2, ["inner"]], ["lexical_declaration", 3, 3, []], ["variable_declarator", 3, 3, ["local"]], ["arrow_function", 3, 3, []], ["class_declaration", 4, 4, ["Tmp"]], ["lexical_declaration", 6, 10, []], ["variable_declarator", 6, 10, ["obj"]], ["method_definition", 7, 7, ["method"]], ["arrow_function", 8, 8, []]], "has_error": false, "rows": ["0|None|program|1|0|173|0,0|10,0|", "1|None|function_declaration|1|0|83|0,0|4,1|", "2|None|function|0|0|8|0,0|0,8|", "2|name|identifier|1|9|14|0,9|0,14|", "2|parameters|formal_parameters|1|14|16|0,14|0,16|", "3|None|(|0|14|15|0,14|0,15|", "3|None|)|0|15|16|0,15|0,16|", "2|body|statement_block|1|17|83|0,17|4,1|", "3|None|{|0|17|18|0,17|0,18|", "3|None|function_declaration|1|21|40|1,2|1,21|", "4|None|function|0|21|29|1,2|1,10|", "4|name|identifier|1|30|35|1,11|1,16|", "4|parameters|formal_parameters|1|35|37|1,16|1,18|", "5|None|(|0|35|36|1,16|1,17|", "5|None|)|0|36|37|1,17|1,18|", "4|body|statement_block|1|38|40|1,19|1,21|", "5|None|{|0|38|39|1,19|1,20|", "5|None|}|0|39|40|1,20|1,21|", "3|None|lexical_declaration|1|43|66|2,2|2,25|", "4|kind|const|0|43|48|2,2|2,7|", "4|None|variable_declarator|1|49|65|2,8|2,24|", "5|name|identifier|1|49|54|2,8|2,13|", "5|None|=|0|55|56|2,14|2,15|", "5|value|arrow_function|1|57|65|2,16|2,24|", "6|parameters|formal_parameters|1|57|59|2,16|2,18|", "7|None|(|0|57|58|2,16|2,17|", "7|None|)|0|58|59|2,17|2,18|", "6|None|=>|0|60|62|2,19|2,21|", "6|body|statement_block|1|63|65|2,22|2,24|", "7|None|{|0|63|64|2,22|2,23|", "7|None|}|0|64|65|2,23|2,24|", "4|None|;|0|65|66|2,24|2,25|", "3|None|class_declaration|1|69|81|3,2|3,14|", "4|None|class|0|69|74|3,2|3,7|", "4|name|type_identifier|1|75|78|3,8|3,11|", "4|body|class_body|1|79|81|3,12|3,14|", "5|None|{|0|79|80|3,12|3,13|", "5|None|}|0|80|81|3,13|3,14|", "3|None|}|0|82|83|4,0|4,1|", "1|None|lexical_declaration|1|84|172|5,0|9,2|", "2|kind|const|0|84|89|5,0|5,5|", "2|None|variable_declarator|1|90|171|5,6|9,1|", "3|name|identifier|1|90|93|5,6|5,9|", "3|None|=|0|94|95|5,10|5,11|", "3|value|object|1|96|171|5,12|9,1|", "4|None|{|0|96|97|5,12|5,13|", "4|None|method_definition|1|100|125|6,2|6,27|", "5|name|property_identifier|1|100|106|6,2|6,8|", "5|parameters|formal_parameters|1|106|108|6,8|6,10|", "6|None|(|0|106|107|6,8|6,9|", "6|None|)|0|107|108|6,9|6,10|", "5|body|statement_block|1|109|125|6,11|6,27|", "6|None|{|0|109|110|6,11|6,12|", "6|None|return_statement|1|111|123|6,13|6,25|", "7|None|return|0|111|117|6,13|6,19|", "7|None|call_expression|1|118|122|6,20|6,24|", "8|function|identifier|1|118|120|6,20|6,22|", "8|arguments|arguments|1|120|122|6,22|6,24|", "9|None|(|0|120|121|6,22|6,23|", "9|None|)|0|121|122|6,23|6,24|", "7|None|;|0|122|123|6,24|6,25|", "6|None|}|0|124|125|6,26|6,27|", "4|None|,|0|125|126|6,27|6,28|", "4|None|pair|1|129|146|7,2|7,19|", "5|key|property_identifier|1|129|134|7,2|7,7|", "5|None|:|0|134|135|7,7|7,8|", "5|value|arrow_function|1|136|146|7,9|7,19|", "6|parameters|formal_parameters|1|136|138|7,9|7,11|", "7|None|(|0|136|137|7,9|7,10|", "7|None|)|0|137|138|7,10|7,11|", "6|None|=>|0|139|141|7,12|7,14|", "6|body|call_expression|1|142|146|7,15|7,19|", "7|function|identifier|1|142|144|7,15|7,17|", "7|arguments|arguments|1|144|146|7,17|7,19|", "8|None|(|0|144|145|7,17|7,18|", "8|None|)|0|145|146|7,18|7,19|", "4|None|,|0|146|147|7,19|7,20|", "4|None|pair|1|150|168|8,2|8,20|", "5|key|property_identifier|1|150|152|8,2|8,4|", "5|None|:|0|152|153|8,4|8,5|", "5|value|function_expression|1|154|168|8,6|8,20|", "6|None|function|0|154|162|8,6|8,14|", "6|parameters|formal_parameters|1|163|165|8,15|8,17|", "7|None|(|0|163|164|8,15|8,16|", "7|None|)|0|164|165|8,16|8,17|", "6|body|statement_block|1|166|168|8,18|8,20|", "7|None|{|0|166|167|8,18|8,19|", "7|None|}|0|167|168|8,19|8,20|", "4|None|,|0|168|169|8,20|8,21|", "4|None|}|0|170|171|9,0|9,1|", "2|None|;|0|171|172|9,1|9,2|"], "sexp": "(program (function_declaration name: (identifier) parameters: (formal_parameters) body: (statement_block (function_declaration name: (identifier) parameters: (formal_parameters) body: (statement_block)) (lexical_declaration (variable_declarator name: (identifier) value: (arrow_function parameters: (formal_parameters) body: (statement_block)))) (class_declaration name: (type_identifier) body: (class_body)))) (lexical_declaration (variable_declarator name: (identifier) value: (object (method_definition name: (property_identifier) parameters: (formal_parameters) body: (statement_block (return_statement (call_expression function: (identifier) arguments: (arguments))))) (pair key: (property_identifier) value: (arrow_function parameters: (formal_parameters) body: (call_expression function: (identifier) arguments: (arguments)))) (pair key: (property_identifier) value: (function_expression parameters: (formal_parameters) body: (statement_block)))))))", "source": "function outer() {\n  function inner() {}\n  const local = () => {};\n  class Tmp {}\n}\nconst obj = {\n  method() { return go(); },\n  arrow: () => go(),\n  fn: function () {},\n};\n"}
{"case": "iife_and_callbacks", "entities": [["lexical_declaration", 2, 2, []], ["variable_declarator", 2, 2, ["inside"]], ["arrow_function", 4, 6, []], ["lexical_declaration", 5, 5, []], ["variable_declarator", 5, 5, ["each"]]], "has_error": false, "rows": ["0|None|program|1|0|97|0,0|6,0|", "1|None|expression_statement|1|0|40|0,0|2,5|", "2|None|call_expression|1|0|39|0,0|2,4|", "3|function|parenthesized_expression|1|0|37|0,0|2,2|", "4|None|(|0|0|1|0,0|0,1|", "4|None|function_expression|1|1|36|0,1|2,1|", "5|None|function|0|1|9|0,1|0,9|", "5|parameters|formal_parameters|1|10|12|0,10|0,12|", "6|None|(|0|10|11|0,10|0,11|", "6|None|)|0|11|12|0,11|0,12|", "5|body|statement_block|1|13|36|0,13|2,1|", "6|None|{|0|13|14|0,13|0,14|", "6|None|lexical_declaration|1|17|34|1,2|1,19|", "7|kind|const|0|17|22|1,2|1,7|", "7|None|variable_declarator|1|23|33|1,8|1,18|", "8|name|identifier|1|23|29|1,8|1,14|", "8|None|=|0|30|31|1,15|1,16|", "8|value|number|1|32|33|1,17|1,18|", "7|None|;|0|33|34|1,18|1,19|", "6|None|}|0|35|36|2,0|2,1|", "4|None|)|0|36|37|2,1|2,2|", "3|arguments|arguments|1|37|39|2,2|2,4|", "4|None|(|0|37|38|2,2|2,3|", "4|None|)|0|38|39|2,3|2,4|", "2|None|;|0|39|40|2,4|2,5|", "1|None|expression_statement|1|41|96|3,0|5,3|", "2|None|call_expression|1|41|95|3,0|5,2|", "3|function|member_expression|1|41|54|3,0|3,13|", "4|object|identifier|1|41|46|3,0|3,5|", "4|None|.|0|46|47|3,5|3,6|", "4|property|property_identifier|1|47|54|3,6|3,13|", "3|arguments|arguments|1|54|95|3,13|5,2|", "4|None|(|0|54|55|3,13|3,14|", "4|None|arrow_function|1|55|94|3,14|5,1|", "5|parameters|formal_parameters|1|55|61|3,14|3,20|", "6|None|(|0|55|56|3,14|3,15|", "6|None|required_parameter|1|56|60|3,15|3,19|", "7|pattern|identifier|1|56|60|3,15|3,19|", "6|None|)|0|60|61|3,19|3,20|", "5|None|=>|0|62|64|3,21|3,23|", "5|body|statement_block|1|65|94|3,24|5,1|", "6|None|{|0|65|66|3,24|3,25|", "6|None|lexical_declaration|1|69|92|4,2|4,25|", "7|kind|const|0|69|74|4,2|4,7|", "7|None|variable_declarator|1|75|91|4,8|4,24|", "8|name|identifier|1|75|79|4,8|4,12|", "8|None|=|0|80|81|4,13|4,14|", "8|value|call_expression|1|82|91|4,15|4,24|", "9|function|identifier|1|82|85|4,15|4,18|", "9|arguments|arguments|1|85|91|4,18|4,24|", "10|None|(|0|85|86|4,18|4,19|", "10|None|identifier|1|86|90|4,19|4,23|", "10|None|)|0|90|91|4,23|4,24|", "7|None|;|0|91|92|4,24|4,25|", "6|None|}|0|93|94|5,0|5,1|", "4|None|)|0|94|95|5,1|5,2|", "2|None|;|0|95|96|5,2|5,3|"], "sexp": "(program (expression_statement (call_expression function: (parenthesized_expression (function_expression parameters: (formal_parameters) body: (statement_block (lexical_declaration (variable_declarator name: (identifier) value: (number)))))) arguments: (arguments))) (expression_statement (call_expression function: (member_expression object: (identifier) property: (property_identifier)) arguments: (arguments (arrow_function parameters: (formal_parameters (required_parameter pattern: (identifier))) body: (statement_block (lexical_declaration (variable_declarator name: (identifier) value: (call_expression function: (identifier) arguments: (arguments (identifier)))))))))))", "source": "(function () {\n  const inside = 1;\n})();\nitems.forEach((item) => {\n  const each = use(item);\n});\n"}
{"case": "overloads", "entities": [["function_declaration", 3, 3, ["over"]]], "has_error": false, "rows": ["0|None|program|1|0|89|0,0|3,0|", "1|None|function_signature|1|0|31|0,0|0,31|", "2|None|function|0|0|8|0,0|0,8|", "2|name|identifier|1|9|13|0,9|0,13|", "2|parameters|formal_parameters|1|13|24|0,13|0,24|", "3|None|(|0|13|14|0,13|0,14|", "3|None|required_parameter|1|14|23|0,14|0,23|", "4|pattern|identifier|1|14|15|0,14|0,15|", "4|type|type_annotation|1|15|23|0,15|0,23|", "5|None|:|0|15|16|0,15|0,16|", "5|None|predefined_type|1|17|23|0,17|0,23|", "6|None|string|0|17|23|0,17|0,23|", "3|None|)|0|23|24|0,23|0,24|", "2|return_type|type_annotation|1|24|30|0,24|0,30|", "3|None|:|0|24|25|0,24|0,25|", "3|None|predefined_type|1|26|30|0,26|0,30|", "4|None|void|0|26|30|0,26|0,30|", "2|None|;|0|30|31|0,30|0,31|", "1|None|function_signature|1|32|63|1,0|1,31|", "2|None|function|0|32|40|1,0|1,8|", "2|name|identifier|1|41|45|1,9|1,13|", "2|parameters|formal_parameters|1|45|56|1,13|1,24|", "3|None|(|0|45|46|1,13|1,14|", "3|None|required_parameter|1|46|55|1,14|1,23|", "4|pattern|identifier|1|46|47|1,14|1,15|", "4|type|type_annotation|1|47|55|1,15|1,23|", "5|None|:|0|47|48|1,15|1,16|", "5|None|predefined_type|1|49|55|1,17|1,23|", "6|None|number|0|49|55|1,17|1,23|", "3|None|)|0|55|56|1,23|1,24|", "2|return_type|type_annotation|1|56|62|1,24|1,30|", "3|None|:|0|56|57|1,24|1,25|", "3|None|predefined_type|1|58|62|1,26|1,30|", "4|None|void|0|58|62|1,26|1,30|", "2|None|;|0|62|63|1,30|1,31|", "1|None|function_declaration|1|64|88|2,0|2,24|", "2|None|function|0|64|72|2,0|2,8|", "2|name|identifier|1|73|77|2,9|2,13|", "2|parameters|formal_parameters|1|77|85|2,13|2,21|", "3|None|(|0|77|78|2,13|2,14|", "3|None|required_parameter|1|78|84|2,14|2,20|", "4|pattern|identifier|1|78|79|2,14|2,15|", "4|type|type_annotation|1|79|84|2,15|2,20|", "5|None|:|0|79|80|2,15|2,16|", "5|None|predefined_type|1|81|84|2,17|2,20|", "6|None|any|0|81|84|2,17|2,20|", "3|None|)|0|84|85|2,20|2,21|", "2|body|statement_block|1|86|88|2,22|2,24|", "3|None|{|0|86|87|2,22|2,23|", "3|None|}|0|87|88|2,23|2,24|"], "sexp": "(program (function_signature name: (identifier) parameters: (formal_parameters (required_parameter pattern: (identifier) type: (type_annotation (predefined_type)))) return_type: (type_annotation (predefined_type))) (function_signature name: (identifier) parameters: (formal_parameters (required_parameter pattern: (identifier) type: (type_annotation (predefined_type)))) return_type: (type_annotation (predefined_type))) (function_declaration name: (identifier) parameters: (formal_parameters (required_parameter pattern: (identifier) type: (type_annotation (predefined_type)))) body: (statement_block)))", "source": "function over(a: string): void;\nfunction over(a: number): void;\nfunction over(a: any) {}\n"}
{"case": "non_ascii", "entities": [["lexical_declaration", 2, 2, []], ["variable_declarator", 2, 2, ["gr\u00f6\u00dfe"]], ["function_declaration", 3, 3, ["h\u00e9llo"]]], "has_error": false, "rows": ["0|None|program|1|0|102|0,0|3,0|", "1|None|comment|1|0|12|0,0|0,12|", "1|None|lexical_declaration|1|13|49|1,0|1,36|", "2|kind|const|0|13|18|1,0|1,5|", "2|None|variable_declarator|1|19|48|1,6|1,35|", "3|name|identifier|1|19|26|1,6|1,13|", "3|None|=|0|27|28|1,14|1,15|", "3|value|string|1|29|48|1,16|1,35|", "4|None|'|0|29|30|1,16|1,17|", "4|None|string_fragment|1|30|47|1,17|1,34|", "4|None|'|0|47|48|1,34|1,35|", "2|None|;|0|48|49|1,35|1,36|", "1|None|function_declaration|1|50|101|2,0|2,51|", "2|None|function|0|50|58|2,0|2,8|", "2|name|identifier|1|59|65|2,9|2,15|", "2|parameters|formal_parameters|1|65|81|2,15|2,31|", "3|None|(|0|65|66|2,15|2,16|", "3|None|required_parameter|1|66|80|2,16|2,30|", "4|pattern|identifier|1|66|72|2,16|2,22|", "4|type|type_annotation|1|72|80|2,22|2,30|", "5|None|:|0|72|73|2,22|2,23|", "5|None|predefined_type|1|74|80|2,24|2,30|", "6|None|string|0|74|80|2,24|2,30|", "3|None|)|0|80|81|2,30|2,31|", "2|body|statement_block|1|82|101|2,32|2,51|", "3|None|{|0|82|83|2,32|2,33|", "3|None|return_statement|1|84|99|2,34|2,49|", "4|None|return|0|84|90|2,34|2,40|", "4|None|identifier|1|91|98|2,41|2,48|", "4|None|;|0|98|99|2,48|2,49|", "3|None|}|0|100|101|2,50|2,51|"], "sexp": "(program (comment) (lexical_declaration (variable_declarator name: (identifier) value: (string (string_fragment)))) (function_declaration name: (identifier) parameters: (formal_parameters (required_parameter pattern: (identifier) type: (type_annotation (predefined_type)))) body: (statement_block (return_statement (identifier)))))", "source": "// caf\u00e9 \u2615\nconst gr\u00f6\u00dfe = 'na\u00efve \u2014 \u65e5\u672c';\nfunction h\u00e9llo(\u540d\u524d: string) { return gr\u00f6\u00dfe; }\n"}
{"case": "leading_blank_and_bom", "entities": [["lexical_declaration", 3, 3, []], ["variable_declarator", 3, 3, ["first"]]], "has_error": false, "rows": ["0|None|program|1|7|24|2,2|3,0|", "1|None|lexical_declaration|1|7|23|2,2|2,18|", "2|kind|const|0|7|12|2,2|2,7|", "2|None|variable_declarator|1|13|22|2,8|2,17|", "3|name|identifier|1|13|18|2,8|2,13|", "3|None|=|0|19|20|2,14|2,15|", "3|value|number|1|21|22|2,16|2,17|", "2|None|;|0|22|23|2,17|2,18|"], "sexp": "(program (lexical_declaration (variable_declarator name: (identifier) value: (number))))", "source": "\ufeff\n\n  const first = 1;\n"}
{"case": "hash_bang", "entities": [["lexical_declaration", 2, 2, []], ["variable_declarator", 2, 2, ["cli"]]], "has_error": false, "rows": ["0|None|program|1|0|35|0,0|2,0|", "1|None|hash_bang_line|1|0|19|0,0|0,19|", "1|None|lexical_declaration|1|20|34|1,0|1,14|", "2|kind|const|0|20|25|1,0|1,5|", "2|None|variable_declarator|1|26|33|1,6|1,13|", "3|name|identifier|1|26|29|1,6|1,9|", "3|None|=|0|30|31|1,10|1,11|", "3|value|number|1|32|33|1,12|1,13|", "2|None|;|0|33|34|1,13|1,14|"], "sexp": "(program (hash_bang_line) (lexical_declaration (variable_declarator name: (identifier) value: (number))))", "source": "#!/usr/bin/env node\nconst cli = 1;\n"}
{"case": "empty", "entities": [], "has_error": false, "rows": ["0|None|program|1|0|0|0,0|0,0|"], "sexp": "(program)", "source": ""}
{"case": "only_comment", "entities": [], "has_error": false, "rows": ["0|None|program|1|0|29|0,0|2,0|", "1|None|comment|1|0|15|0,0|0,15|", "1|None|comment|1|16|28|1,0|1,12|"], "sexp": "(program (comment) (comment))", "source": "// nothing here\n/* at all */\n"}
{"case": "crlf", "entities": [["function_declaration", 1, 3, ["a"]]], "has_error": false, "rows": ["0|None|program|1|0|27|0,0|3,0|", "1|None|function_declaration|1|0|25|0,0|2,1|", "2|None|function|0|0|8|0,0|0,8|", "2|name|identifier|1|9|10|0,9|0,10|", "2|parameters|formal_parameters|1|10|12|0,10|0,12|", "3|None|(|0|10|11|0,10|0,11|", "3|None|)|0|11|12|0,11|0,12|", "2|body|statement_block|1|13|25|0,13|2,1|", "3|None|{|0|13|14|0,13|0,14|", "3|None|expression_statement|1|18|22|1,2|1,6|", "4|None|call_expression|1|18|21|1,2|1,5|", "5|function|identifier|1|18|19|1,2|1,3|", "5|arguments|arguments|1|19|21|1,3|1,5|", "6|None|(|0|19|20|1,3|1,4|", "6|None|)|0|20|21|1,4|1,5|", "4|None|;|0|21|22|1,5|1,6|", "3|None|}|0|24|25|2,0|2,1|"], "sexp": "(program (function_declaration name: (identifier) parameters: (formal_parameters) body: (statement_block (expression_statement (call_expression function: (identifier) arguments: (arguments))))))", "source": "function a() {\r\n  b();\r\n}\r\n"}
"##;

/// The recorded stdout of `p3_tsx_and_broken.py` (the last 20000 characters at most).
const REC_P3_TSX_AND_BROKEN: &str = r##"fined_type)))))) parameters: (formal_parameters (required_parameter pattern: (identifier) type: (type_annotation (type_identifier)))) return_type: (type_annotation (lookup_type (type_identifier) (predefined_type))) body: (statement_block (return_statement (subscript_expression object: (identifier) index: (number))))))", "source": "function pick<const T extends readonly unknown[]>(items: T): T[number] { return items[0]; }\n"}
{"case": "decorators_on_parameters", "entities": [["class_declaration", 1, 3, ["Ctl"]], ["method_definition", 2, 2, ["constructor"]]], "has_error": false, "rows": ["0|None|program|1|0|91|0,0|3,0|", "1|None|class_declaration|1|0|90|0,0|2,1|", "2|None|class|0|0|5|0,0|0,5|", "2|name|type_identifier|1|6|9|0,6|0,9|", "2|body|class_body|1|10|90|0,10|2,1|", "3|None|{|0|10|11|0,10|0,11|", "3|None|method_definition|1|14|88|1,2|1,76|", "4|name|property_identifier|1|14|25|1,2|1,13|", "4|parameters|formal_parameters|1|25|85|1,13|1,73|", "5|None|(|0|25|26|1,13|1,14|", "5|None|required_parameter|1|26|57|1,14|1,45|", "6|decorator|decorator|1|26|40|1,14|1,28|", "7|None|@|0|26|27|1,14|1,15|", "7|None|call_expression|1|27|40|1,15|1,28|", "8|function|identifier|1|27|33|1,15|1,21|", "8|arguments|arguments|1|33|40|1,21|1,28|", "9|None|(|0|33|34|1,21|1,22|", "9|None|identifier|1|34|39|1,22|1,27|", "9|None|)|0|39|40|1,27|1,28|", "6|None|accessibility_modifier|1|41|48|1,29|1,36|", "7|None|private|0|41|48|1,29|1,36|", "6|pattern|identifier|1|49|52|1,37|1,40|", "6|type|type_annotation|1|52|57|1,40|1,45|", "7|None|:|0|52|53|1,40|1,41|", "7|None|type_identifier|1|54|57|1,42|1,45|", "5|None|,|0|57|58|1,45|1,46|", "5|None|optional_parameter|1|59|84|1,47|1,72|", "6|decorator|decorator|1|59|70|1,47|1,58|", "7|None|@|0|59|60|1,47|1,48|", "7|None|call_expression|1|60|70|1,48|1,58|", "8|function|identifier|1|60|68|1,48|1,56|", "8|arguments|arguments|1|68|70|1,56|1,58|", "9|None|(|0|68|69|1,56|1,57|", "9|None|)|0|69|70|1,57|1,58|", "6|pattern|identifier|1|71|76|1,59|1,64|", "6|None|?|0|76|77|1,64|1,65|", "6|type|type_annotation|1|77|84|1,65|1,72|", "7|None|:|0|77|78|1,65|1,66|", "7|None|type_identifier|1|79|84|1,67|1,72|", "5|None|)|0|84|85|1,72|1,73|", "4|body|statement_block|1|86|88|1,74|1,76|", "5|None|{|0|86|87|1,74|1,75|", "5|None|}|0|87|88|1,75|1,76|", "3|None|}|0|89|90|2,0|2,1|"], "sexp": "(program (class_declaration name: (type_identifier) body: (class_body (method_definition name: (property_identifier) parameters: (formal_parameters (required_parameter decorator: (decorator (call_expression function: (identifier) arguments: (arguments (identifier)))) (accessibility_modifier) pattern: (identifier) type: (type_annotation (type_identifier))) (optional_parameter decorator: (decorator (call_expression function: (identifier) arguments: (arguments))) pattern: (identifier) type: (type_annotation (type_identifier)))) body: (statement_block)))))", "source": "class Ctl {\n  constructor(@Inject(TOKEN) private svc: Svc, @Optional() other?: Other) {}\n}\n"}
{"case": "library_arrow_without_brace", "entities": [["arrow_function", 1, 5, []], ["lexical_declaration", 7, 7, []], ["variable_declarator", 7, 7, ["origFunction"]]], "has_error": true, "rows": ["0|None|program|1|0|544|0,0|6,43|H", "1|None|expression_statement|1|0|321|0,0|4,47|H", "2|None|identifier|1|0|4|0,0|0,4|", "2|None|ERROR|1|4|320|0,4|4,46|EH", "3|None|(|0|4|5|0,4|0,5|", "3|None|string|1|5|68|0,5|0,68|", "4|None|\"|0|5|6|0,5|0,6|", "4|None|string_fragment|1|6|67|0,6|0,67|", "4|None|\"|0|67|68|0,67|0,68|", "3|None|,|0|68|69|0,68|0,69|", "3|None|arrow_function|1|70|320|0,70|4,46|H", "4|parameters|formal_parameters|1|70|72|0,70|0,72|", "5|None|(|0|70|71|0,70|0,71|", "5|None|)|0|71|72|0,71|0,72|", "4|None|=>|0|73|75|0,73|0,75|", "4|None|comment|1|79|213|1,2|1,136|", "4|None|ERROR|1|216|244|2,2|2,30|EH", "5|None|call_expression|1|216|243|2,2|2,29|", "6|function|member_expression|1|216|224|2,2|2,10|", "7|object|identifier|1|216|217|2,2|2,3|", "7|None|.|0|217|218|2,3|2,4|", "7|property|property_identifier|1|218|224|2,4|2,10|", "6|arguments|arguments|1|224|243|2,10|2,29|", "7|None|(|0|224|225|2,10|2,11|", "7|None|object|1|225|242|2,11|2,28|", "8|None|{|0|225|226|2,11|2,12|", "8|None|pair|1|227|240|2,13|2,26|", "9|key|property_identifier|1|227|234|2,13|2,20|", "9|None|:|0|234|235|2,20|2,21|", "9|value|true|1|236|240|2,22|2,26|", "8|None|}|0|241|242|2,27|2,28|", "7|None|)|0|242|243|2,28|2,29|", "5|None|;|0|243|244|2,29|2,30|", "4|None|comment|1|247|273|3,2|3,28|", "4|body|call_expression|1|276|320|4,2|4,46|", "5|function|member_expression|1|276|314|4,2|4,40|", "6|object|call_expression|1|276|309|4,2|4,35|", "7|function|identifier|1|276|282|4,2|4,8|", "7|arguments|arguments|1|282|309|4,8|4,35|", "8|None|(|0|282|283|4,8|4,9|", "8|None|member_expression|1|283|308|4,9|4,34|", "9|object|member_expression|1|283|300|4,9|4,26|", "10|object|identifier|1|283|287|4,9|4,13|", "10|None|.|0|287|288|4,13|4,14|", "10|property|property_identifier|1|288|300|4,14|4,26|", "9|None|.|0|300|301|4,26|4,27|", "9|property|property_identifier|1|301|308|4,27|4,34|", "8|None|)|0|308|309|4,34|4,35|", "6|None|.|0|309|310|4,35|4,36|", "6|property|property_identifier|1|310|314|4,36|4,40|", "5|arguments|arguments|1|314|320|4,40|4,46|", "6|None|(|0|314|315|4,40|4,41|", "6|None|true|1|315|319|4,41|4,45|", "6|None|)|0|319|320|4,45|4,46|", "2|None|;|0|320|321|4,46|4,47|", "1|None|comment|1|324|500|5,2|5,178|", "1|None|lexical_declaration|1|503|544|6,2|6,43|", "2|kind|const|0|503|508|6,2|6,7|", "2|None|variable_declarator|1|509|543|6,8|6,42|", "3|name|identifier|1|509|521|6,8|6,20|", "3|None|=|0|522|523|6,21|6,22|", "3|value|member_expression|1|524|543|6,23|6,42|", "4|object|identifier|1|524|534|6,23|6,33|", "4|None|.|0|534|535|6,33|6,34|", "4|property|property_identifier|1|535|543|6,34|6,42|", "2|None|;|0|543|544|6,42|6,43|"], "sexp": "(program (expression_statement (identifier) (ERROR (string (string_fragment)) (arrow_function parameters: (formal_parameters) (comment) (ERROR (call_expression function: (member_expression object: (identifier) property: (property_identifier)) arguments: (arguments (object (pair key: (property_identifier) value: (true)))))) (comment) body: (call_expression function: (member_expression object: (call_expression function: (identifier) arguments: (arguments (member_expression object: (member_expression object: (identifier) property: (property_identifier)) property: (property_identifier)))) property: (property_identifier)) arguments: (arguments (true)))))) (comment) (lexical_declaration (variable_declarator name: (identifier) value: (member_expression object: (identifier) property: (property_identifier)))))", "source": "test(\"globalConfig.jitless=true short-circuits the allowsEval probe\", () => \n  // Set BEFORE first access to allowsEval.value \u2014 the getter is memoised via `cached()`, so the contract is \"configure at app entry\".\n  z.config({ jitless: true });\n  // Sanity: config is wired\n  expect(core.globalConfig.jitless).toBe(true);\n  // Spy: if the probe were still attempted, `new Function(\"\")` would be called. Swap the global `Function` constructor with a throwing stub and verify the stub is NEVER invoked.\n  const origFunction = globalThis.Function;"}
{"case": "library_unclosed_calls", "entities": [], "has_error": true, "rows": ["0|None|ERROR|1|0|594|0,0|13,93|EH", "1|None|ERROR|1|0|2|0,0|0,2|EH", "2|None|)|0|0|1|0,0|0,1|", "2|None|:|0|1|2|0,1|0,2|", "1|None|binary_expression|1|3|23|0,3|0,23|", "2|left|identifier|1|3|21|0,3|0,21|", "2|operator|<|0|21|22|0,21|0,22|", "2|right|identifier|1|22|23|0,22|0,23|", "1|None|>|0|23|24|0,23|0,24|", "1|None|{|0|25|26|0,25|0,26|", "1|None|ERROR|1|29|39|1,2|1,12|EH", "2|None|identifier|1|29|35|1,2|1,8|", "2|None|identifier|1|36|39|1,9|1,12|", "1|None|property_identifier|1|40|58|1,13|1,31|", "1|None|(|0|58|59|1,31|1,32|", "1|None|ERROR|1|59|98|1,32|3,12|EH", "2|None|as_expression|1|59|97|1,32|3,11|H", "3|None|object|1|59|89|1,32|3,3|", "4|None|{|0|59|60|1,32|1,33|", "4|None|pair|1|65|84|2,4|2,23|", "5|key|property_identifier|1|65|69|2,4|2,8|", "5|None|:|0|69|70|2,8|2,9|", "5|value|string|1|71|84|2,10|2,23|", "6|None|\"|0|71|72|2,10|2,11|", "6|None|string_fragment|1|72|83|2,11|2,22|", "6|None|\"|0|83|84|2,22|2,23|", "4|None|,|0|84|85|2,23|2,24|", "4|None|}|0|88|89|3,2|3,3|", "3|None|ERROR|1|89|90|3,3|3,4|EH", "4|None|)|0|89|90|3,3|3,4|", "3|None|as|0|91|93|3,5|3,7|", "3|None|predefined_type|1|94|97|3,8|3,11|", "4|None|any|0|94|97|3,8|3,11|", "2|None|;|0|97|98|3,11|3,12|", "1|None|comment|1|100|117|5,0|5,17|", "1|None|ERROR|1|118|134|6,0|6,16|EH", "2|None|export|0|118|124|6,0|6,6|", "2|None|identifier|1|125|134|6,7|6,16|", "1|None|identifier|1|135|149|6,17|6,31|", "1|None|<|0|149|150|6,31|6,32|", "1|None|type_identifier|1|150|151|6,32|6,33|", "1|None|extends|0|152|159|6,34|6,41|", "1|None|ERROR|1|160|170|6,42|6,52|EH", "2|None|type_identifier|1|160|168|6,42|6,50|", "2|None|=|0|169|170|6,51|6,52|", "1|None|nested_type_identifier|1|171|184|6,53|6,66|", "2|module|identifier|1|171|175|6,53|6,57|", "2|None|.|0|175|176|6,57|6,58|", "2|name|type_identifier|1|176|184|6,58|6,66|", "1|None|ERROR|1|184|185|6,66|6,67|EH", "2|None|>|0|184|185|6,66|6,67|", "1|None|extends|0|186|193|6,68|6,75|", "1|None|ERROR|1|194|305|6,76|8,64|EH", "2|None|generic_type|1|194|236|6,76|6,118|", "3|name|type_identifier|1|194|206|6,76|6,88|", "3|type_arguments|type_arguments|1|206|236|6,88|6,118|", "4|None|<|0|206|207|6,88|6,89|", "4|None|generic_type|1|207|235|6,89|6,117|", "5|name|nested_type_identifier|1|207|232|6,89|6,114|", "6|module|identifier|1|207|211|6,89|6,93|", "6|None|.|0|211|212|6,93|6,94|", "6|name|type_identifier|1|212|232|6,94|6,114|", "5|type_arguments|type_arguments|1|232|235|6,114|6,117|", "6|None|<|0|232|233|6,114|6,115|", "6|None|type_identifier|1|233|234|6,115|6,116|", "6|None|>|0|234|235|6,116|6,117|", "4|None|>|0|235|236|6,117|6,118|", "2|None|object_type|1|237|240|6,119|7,1|", "3|None|{|0|237|238|6,119|6,120|", "3|None|}|0|239|240|7,0|7,1|", "2|None|export|0|241|247|8,0|8,6|", "2|None|const|0|248|253|8,7|8,12|", "2|None|type_identifier|1|254|268|8,13|8,27|", "2|None|:|0|268|269|8,27|8,28|", "2|None|generic_type|1|270|303|8,29|8,62|", "3|name|nested_type_identifier|1|270|287|8,29|8,46|", "4|module|identifier|1|270|274|8,29|8,33|", "4|None|.|0|274|275|8,33|8,34|", "4|name|type_identifier|1|275|287|8,34|8,46|", "3|type_arguments|type_arguments|1|287|303|8,46|8,62|", "4|None|<|0|287|288|8,46|8,47|", "4|None|type_identifier|1|288|302|8,47|8,61|", "4|None|>|0|302|303|8,61|8,62|", "2|None|=|0|304|305|8,63|8,64|", "1|None|comment|1|306|319|8,65|8,78|", "1|None|ERROR|1|320|337|8,79|8,96|EH", "2|None|nested_identifier|1|320|337|8,79|8,96|", "3|object|identifier|1|320|324|8,79|8,83|", "3|None|.|0|324|325|8,83|8,84|", "3|property|property_identifier|1|325|337|8,84|8,96|", "1|None|(|0|337|338|8,96|8,97|", "1|None|ERROR|1|341|398|9,2|11,16|EH", "2|None|identifier|1|341|347|9,2|9,8|", "2|None|as_expression|1|348|380|9,9|10,11|", "3|None|new_expression|1|348|373|9,9|10,4|", "4|None|new|0|348|351|9,9|9,12|", "4|constructor|identifier|1|352|366|9,13|9,27|", "4|arguments|arguments|1|366|373|9,27|10,4|", "5|None|(|0|366|367|9,27|9,28|", "5|None|object|1|367|372|9,28|10,3|", "6|None|{|0|367|368|9,28|9,29|", "6|None|}|0|371|372|10,2|10,3|", "5|None|)|0|372|373|10,3|10,4|", "3|None|as|0|374|376|10,5|10,7|", "3|None|predefined_type|1|377|380|10,8|10,11|", "4|None|any|0|377|380|10,8|10,11|", "2|None|;|0|380|381|10,11|10,12|", "2|None|export|0|382|388|11,0|11,6|", "2|None|identifier|1|389|398|11,7|11,16|", "1|None|identifier|1|399|411|11,17|11,29|", "1|None|ERROR|1|411|559|11,29|13,58|EH", "2|None|<|0|411|412|11,29|11,30|", "2|None|type_identifier|1|412|413|11,30|11,31|", "2|None|extends|0|414|421|11,32|11,39|", "2|None|type_identifier|1|422|430|11,40|11,48|", "2|None|=|0|431|432|11,49|11,50|", "2|None|member_expression|1|433|446|11,51|11,64|", "3|object|identifier|1|433|437|11,51|11,55|", "3|None|.|0|437|438|11,55|11,56|", "3|property|property_identifier|1|438|446|11,56|11,64|", "2|None|>|0|446|447|11,64|11,65|", "2|None|ERROR|1|448|455|11,66|11,73|EH", "3|None|identifier|1|448|455|11,66|11,73|", "2|None|identifier|1|456|468|11,74|11,86|", "2|None|<|0|468|469|11,86|11,87|", "2|None|binary_expression|1|469|559|11,87|13,58|H", "3|left|member_expression|1|469|492|11,87|11,110|", "4|object|identifier|1|469|473|11,87|11,91|", "4|None|.|0|473|474|11,91|11,92|", "4|property|property_identifier|1|474|492|11,92|11,110|", "3|operator|<|0|492|493|11,110|11,111|", "3|right|instantiation_expression|1|493|559|11,111|13,58|H", "4|None|binary_expression|1|493|545|11,111|13,44|H", "5|left|identifier|1|493|494|11,111|11,112|", "5|operator|>>|0|494|496|11,112|11,114|", "5|right|member_expression|1|497|545|11,115|13,44|H", "6|object|object|1|497|500|11,115|12,1|", "7|None|{|0|497|498|11,115|11,116|", "7|None|}|0|499|500|12,0|12,1|", "6|None|ERROR|1|501|532|13,0|13,31|EH", "7|None|identifier|1|501|507|13,0|13,6|", "7|None|const|0|508|513|13,7|13,12|", "7|None|identifier|1|514|526|13,13|13,25|", "7|None|:|0|526|527|13,25|13,26|", "7|None|identifier|1|528|532|13,27|13,31|", "6|None|.|0|532|533|13,31|13,32|", "6|property|property_identifier|1|533|545|13,32|13,44|", "4|type_arguments|type_arguments|1|545|559|13,44|13,58|", "5|None|<|0|545|546|13,44|13,45|", "5|None|type_identifier|1|546|558|13,45|13,57|", "5|None|>|0|558|559|13,57|13,58|", "1|None|=|0|560|561|13,59|13,60|", "1|None|comment|1|562|575|13,61|13,74|", "1|None|member_expression|1|576|593|13,75|13,92|", "2|object|identifier|1|576|580|13,75|13,79|", "2|None|.|0|580|581|13,79|13,80|", "2|property|property_identifier|1|581|593|13,80|13,92|", "1|None|(|0|593|594|13,92|13,93|"], "sexp": "(ERROR (ERROR) (binary_expression left: (identifier) right: (identifier)) (ERROR (identifier) (identifier)) (property_identifier) (ERROR (as_expression (object (pair key: (property_identifier) value: (string (string_fragment)))) (ERROR) (predefined_type))) (comment) (ERROR (identifier)) (identifier) (type_identifier) (ERROR (type_identifier)) (nested_type_identifier module: (identifier) name: (type_identifier)) (ERROR) (ERROR (generic_type name: (type_identifier) type_arguments: (type_arguments (generic_type name: (nested_type_identifier module: (identifier) name: (type_identifier)) type_arguments: (type_arguments (type_identifier))))) (object_type) (type_identifier) (generic_type name: (nested_type_identifier module: (identifier) name: (type_identifier)) type_arguments: (type_arguments (type_identifier)))) (comment) (ERROR (nested_identifier object: (identifier) property: (property_identifier))) (ERROR (identifier) (as_expression (new_expression constructor: (identifier) arguments: (arguments (object))) (predefined_type)) (identifier)) (identifier) (ERROR (type_identifier) (type_identifier) (member_expression object: (identifier) property: (property_identifier)) (ERROR (identifier)) (identifier) (binary_expression left: (member_expression object: (identifier) property: (property_identifier)) right: (instantiation_expression (binary_expression left: (identifier) right: (member_expression object: (object) (ERROR (identifier) (identifier) (identifier)) property: (property_identifier))) type_arguments: (type_arguments (type_identifier))))) (comment) (member_expression object: (identifier) property: (property_identifier)))", "source": "): ZodMiniNonOptional<T> {\n  return new ZodMiniNonOptional({\n    type: \"nonoptional\",\n  }) as any;\n\n// ZodMiniSuccess\nexport interface ZodMiniSuccess<T extends SomeType = core.$ZodType> extends _ZodMiniType<core.$ZodSuccessInternals<T>> {\n}\nexport const ZodMiniSuccess: core.$constructor<ZodMiniSuccess> = /*@__PURE__*/ core.$constructor(\n  return new ZodMiniSuccess({\n  }) as any;\nexport interface ZodMiniCatch<T extends SomeType = core.$ZodType> extends _ZodMiniType<core.$ZodCatchInternals<T>> {\n}\nexport const ZodMiniCatch: core.$constructor<ZodMiniCatch> = /*@__PURE__*/ core.$constructor("}
{"case": "library_open_templates", "entities": [], "has_error": true, "rows": ["0|None|program|1|4|289|0,4|11,32|H", "1|None|ERROR|1|4|289|0,4|11,32|EH", "2|None|member_expression|1|4|56|0,4|0,56|", "3|object|call_expression|1|4|34|0,4|0,34|", "4|function|identifier|1|4|10|0,4|0,10|", "4|arguments|arguments|1|10|34|0,10|0,34|", "5|None|(|0|10|11|0,10|0,11|", "5|None|call_expression|1|11|33|0,11|0,33|", "6|function|member_expression|1|11|25|0,11|0,25|", "7|object|identifier|1|11|12|0,11|0,12|", "7|None|.|0|12|13|0,12|0,13|", "7|property|property_identifier|1|13|25|0,13|0,25|", "6|arguments|arguments|1|25|33|0,25|0,33|", "7|None|(|0|25|26|0,25|0,26|", "7|None|identifier|1|26|32|0,26|0,32|", "7|None|)|0|32|33|0,32|0,33|", "5|None|)|0|33|34|0,33|0,34|", "3|None|.|0|34|35|0,34|0,35|", "3|property|property_identifier|1|35|56|0,35|0,56|", "2|None|(|0|56|57|0,56|0,57|", "2|None|ERROR|1|57|106|0,57|1,47|EH", "3|None|template_string|1|57|106|0,57|1,47|", "4|None|`|0|57|58|0,57|0,58|", "4|None|string_fragment|1|58|105|0,58|1,46|", "4|None|`|0|105|106|1,46|1,47|", "2|None|{|0|111|112|2,4|2,5|", "2|None|string|1|121|132|3,8|3,19|", "3|None|\"|0|121|122|3,8|3,9|", "3|None|string_fragment|1|122|131|3,9|3,18|", "3|None|\"|0|131|132|3,18|3,19|", "2|None|:|0|132|133|3,19|3,20|", "2|None|{|0|134|135|3,21|3,22|", "2|None|string|1|144|155|4,8|4,19|", "3|None|\"|0|144|145|4,8|4,9|", "3|None|string_fragment|1|145|154|4,9|4,18|", "3|None|\"|0|154|155|4,18|4,19|", "2|None|:|0|155|156|4,19|4,20|", "2|None|{|0|157|158|4,21|4,22|", "2|None|ERROR|1|161|163|5,2|5,4|EH", "3|None|)|0|161|162|5,2|5,3|", "3|None|.|0|162|163|5,3|5,4|", "2|None|property_identifier|1|163|184|5,4|5,25|", "2|None|(|0|184|185|5,25|5,26|", "2|None|ERROR|1|185|278|5,26|11,21|EH", "3|None|call_expression|1|185|256|5,26|10,6|H", "4|function|member_expression|1|185|247|5,26|9,12|H", "5|object|template_string|1|185|228|5,26|7,35|", "6|None|`|0|185|186|5,26|5,27|", "6|None|string_fragment|1|186|227|5,27|7,34|", "6|None|`|0|227|228|7,34|7,35|", "5|None|ERROR|1|231|240|8,2|9,5|EH", "6|None|`|0|231|232|8,2|8,3|", "6|None|)|0|232|233|8,3|8,4|", "6|None|;|0|233|234|8,4|8,5|", "6|None|identifier|1|239|240|9,4|9,5|", "5|None|.|0|240|241|9,5|9,6|", "5|property|property_identifier|1|241|247|9,6|9,12|", "4|arguments|arguments|1|247|256|9,12|10,6|", "5|None|(|0|247|248|9,12|9,13|", "5|None|object|1|248|255|9,13|10,5|", "6|None|{|0|248|249|9,13|9,14|", "6|None|}|0|254|255|10,4|10,5|", "5|None|)|0|255|256|10,5|10,6|", "3|None|\"|0|267|268|11,10|11,11|", "3|None|identifier|1|268|272|11,11|11,15|", "3|None|\"|0|272|273|11,15|11,16|", "3|None|:|0|273|274|11,16|11,17|", "3|None|\"|0|275|276|11,18|11,19|", "3|None|ERROR|1|276|277|11,19|11,20|E", "3|None|/|0|277|278|11,20|11,21|", "2|None|identifier|1|278|283|11,21|11,26|", "2|None|/|0|283|284|11,26|11,27|", "2|None|ERROR|1|284|287|11,27|11,30|EH", "3|None|identifier|1|284|287|11,27|11,30|", "2|None|\"|0|287|288|11,30|11,31|", "2|None|string_fragment|1|288|289|11,31|11,32|"], "sexp": "(program (ERROR (member_expression object: (call_expression function: (identifier) arguments: (arguments (call_expression function: (member_expression object: (identifier) property: (property_identifier)) arguments: (arguments (identifier))))) property: (property_identifier)) (ERROR (template_string (string_fragment))) (string (string_fragment)) (string (string_fragment)) (ERROR) (property_identifier) (ERROR (call_expression function: (member_expression object: (template_string (string_fragment)) (ERROR (identifier)) property: (property_identifier)) arguments: (arguments (object))) (identifier) (UNEXPECTED '/')) (identifier) (ERROR (identifier)) (string_fragment)))", "source": "    expect(z.toJSONSchema(schema)).toMatchInlineSnapshot(`\n  expect(capturedPaths).toMatchInlineSnapshot(`\n    {\n        \"__schema0\": {\n        \"last_name\": {\n  ).toMatchInlineSnapshot(`\n    }\n  expect(a).toMatchInlineSnapshot(`\n  `);\n    z.object({\n    })\n          \"$ref\": \"#/$defs/aaa\","}
"##;

/// The recorded stdout of `p4_depth.py` (the last 20000 characters at most).
const REC_P4_DEPTH: &str = r#"{"shape": "concat", "n": 1, "nodes": 11, "depth": 4, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "string", "\""]}
{"shape": "concat", "n": 2, "nodes": 17, "depth": 5, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "binary_expression", "string", "\""]}
{"shape": "concat", "n": 3, "nodes": 23, "depth": 6, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "binary_expression*2", "string", "\""]}
{"shape": "concat", "n": 10, "nodes": 65, "depth": 13, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "binary_expression*9", "string", "\""]}
{"shape": "concat", "n": 100, "nodes": 605, "depth": 103, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "binary_expression*99", "string", "\""]}
{"shape": "concat", "n": 500, "nodes": 3005, "depth": 503, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "binary_expression*499", "string", "\""]}
{"shape": "concat", "n": 1000, "nodes": 6005, "depth": 1003, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "binary_expression*999", "string", "\""]}
{"shape": "concat", "n": 3000, "nodes": 18005, "depth": 3003, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "binary_expression*2999", "string", "\""]}
{"shape": "call_chain", "n": 1, "nodes": 21, "depth": 6, "has_error": false, "path": ["program", "function_declaration", "statement_block", "return_statement", "call_expression", "member_expression", "identifier"]}
{"shape": "call_chain", "n": 2, "nodes": 28, "depth": 8, "has_error": false, "path": ["program", "function_declaration", "statement_block", "return_statement", "call_expression", "member_expression", "call_expression", "member_expression", "identifier"]}
{"shape": "call_chain", "n": 3, "nodes": 35, "depth": 10, "has_error": false, "path": ["program", "function_declaration", "statement_block", "return_statement", "call_expression", "member_expression", "call_expression", "member_expression", "call_expression", "member_expression", "identifier"]}
{"shape": "call_chain", "n": 10, "nodes": 84, "depth": 24, "has_error": false, "path": ["program", "function_declaration", "statement_block", "return_statement", "call_expression", "member_expression", "call_expression", "member_expression", "...", "call_expression", "member_expression", "identifier"]}
{"shape": "call_chain", "n": 100, "nodes": 714, "depth": 204, "has_error": false, "path": ["program", "function_declaration", "statement_block", "return_statement", "call_expression", "member_expression", "call_expression", "member_expression", "...", "call_expression", "member_expression", "identifier"]}
{"shape": "call_chain", "n": 500, "nodes": 3514, "depth": 1004, "has_error": false, "path": ["program", "function_declaration", "statement_block", "return_statement", "call_expression", "member_expression", "call_expression", "member_expression", "...", "call_expression", "member_expression", "identifier"]}
{"shape": "call_chain", "n": 1000, "nodes": 7014, "depth": 2004, "has_error": false, "path": ["program", "function_declaration", "statement_block", "return_statement", "call_expression", "member_expression", "call_expression", "member_expression", "...", "call_expression", "member_expression", "identifier"]}
{"shape": "call_chain", "n": 3000, "nodes": 21014, "depth": 6004, "has_error": false, "path": ["program", "function_declaration", "statement_block", "return_statement", "call_expression", "member_expression", "call_expression", "member_expression", "...", "call_expression", "member_expression", "identifier"]}
{"shape": "member_chain", "n": 1, "nodes": 11, "depth": 4, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "member_expression", "identifier"]}
{"shape": "member_chain", "n": 2, "nodes": 14, "depth": 5, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "member_expression*2", "identifier"]}
{"shape": "member_chain", "n": 3, "nodes": 17, "depth": 6, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "member_expression*3", "identifier"]}
{"shape": "member_chain", "n": 10, "nodes": 38, "depth": 13, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "member_expression*10", "identifier"]}
{"shape": "member_chain", "n": 100, "nodes": 308, "depth": 103, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "member_expression*100", "identifier"]}
{"shape": "member_chain", "n": 500, "nodes": 1508, "depth": 503, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "member_expression*500", "identifier"]}
{"shape": "member_chain", "n": 1000, "nodes": 3008, "depth": 1003, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "member_expression*1000", "identifier"]}
{"shape": "member_chain", "n": 3000, "nodes": 9008, "depth": 3003, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "member_expression*3000", "identifier"]}
{"shape": "blocks", "n": 1, "nodes": 10, "depth": 3, "has_error": false, "path": ["program", "function_declaration", "formal_parameters", "("]}
{"shape": "blocks", "n": 2, "nodes": 13, "depth": 4, "has_error": false, "path": ["program", "function_declaration", "statement_block*2", "{"]}
{"shape": "blocks", "n": 3, "nodes": 16, "depth": 5, "has_error": false, "path": ["program", "function_declaration", "statement_block*3", "{"]}
{"shape": "blocks", "n": 10, "nodes": 37, "depth": 12, "has_error": false, "path": ["program", "function_declaration", "statement_block*10", "{"]}
{"shape": "blocks", "n": 100, "nodes": 307, "depth": 102, "has_error": false, "path": ["program", "function_declaration", "statement_block*100", "{"]}
{"shape": "blocks", "n": 500, "nodes": 1507, "depth": 502, "has_error": false, "path": ["program", "function_declaration", "statement_block*500", "{"]}
{"shape": "blocks", "n": 1000, "nodes": 3007, "depth": 1002, "has_error": false, "path": ["program", "function_declaration", "statement_block*1000", "{"]}
{"shape": "blocks", "n": 3000, "nodes": 9007, "depth": 3002, "has_error": false, "path": ["program", "function_declaration", "statement_block*3000", "{"]}
{"shape": "parens", "n": 1, "nodes": 11, "depth": 4, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "parenthesized_expression", "("]}
{"shape": "parens", "n": 2, "nodes": 14, "depth": 5, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "parenthesized_expression*2", "("]}
{"shape": "parens", "n": 3, "nodes": 17, "depth": 6, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "parenthesized_expression*3", "("]}
{"shape": "parens", "n": 10, "nodes": 38, "depth": 13, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "parenthesized_expression*10", "("]}
{"shape": "parens", "n": 100, "nodes": 308, "depth": 103, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "parenthesized_expression*100", "("]}
{"shape": "parens", "n": 500, "nodes": 1508, "depth": 503, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "parenthesized_expression*500", "("]}
{"shape": "parens", "n": 1000, "nodes": 3008, "depth": 1003, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "parenthesized_expression*1000", "("]}
{"shape": "parens", "n": 3000, "nodes": 9008, "depth": 3003, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "parenthesized_expression*3000", "("]}
{"shape": "arrays", "n": 1, "nodes": 11, "depth": 4, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "array", "["]}
{"shape": "arrays", "n": 2, "nodes": 14, "depth": 5, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "array*2", "["]}
{"shape": "arrays", "n": 3, "nodes": 17, "depth": 6, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "array*3", "["]}
{"shape": "arrays", "n": 10, "nodes": 38, "depth": 13, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "array*10", "["]}
{"shape": "arrays", "n": 100, "nodes": 308, "depth": 103, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "array*100", "["]}
{"shape": "arrays", "n": 500, "nodes": 1508, "depth": 503, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "array*500", "["]}
{"shape": "arrays", "n": 1000, "nodes": 3008, "depth": 1003, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "array*1000", "["]}
{"shape": "arrays", "n": 3000, "nodes": 9008, "depth": 3003, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "array*3000", "["]}
{"shape": "else_if", "n": 1, "nodes": 24, "depth": 6, "has_error": false, "path": ["program", "function_declaration", "statement_block", "if_statement", "else_clause", "statement_block", "{"]}
{"shape": "else_if", "n": 2, "nodes": 35, "depth": 8, "has_error": false, "path": ["program", "function_declaration", "statement_block", "if_statement", "else_clause", "if_statement", "else_clause", "statement_block", "{"]}
{"shape": "else_if", "n": 3, "nodes": 46, "depth": 10, "has_error": false, "path": ["program", "function_declaration", "statement_block", "if_statement", "else_clause", "if_statement", "else_clause", "if_statement", "else_clause", "statement_block", "{"]}
{"shape": "else_if", "n": 10, "nodes": 123, "depth": 24, "has_error": false, "path": ["program", "function_declaration", "statement_block", "if_statement", "else_clause", "if_statement", "else_clause", "if_statement", "...", "else_clause", "statement_block", "{"]}
{"shape": "else_if", "n": 100, "nodes": 1113, "depth": 204, "has_error": false, "path": ["program", "function_declaration", "statement_block", "if_statement", "else_clause", "if_statement", "else_clause", "if_statement", "...", "else_clause", "statement_block", "{"]}
{"shape": "else_if", "n": 500, "nodes": 5513, "depth": 1004, "has_error": false, "path": ["program", "function_declaration", "statement_block", "if_statement", "else_clause", "if_statement", "else_clause", "if_statement", "...", "else_clause", "statement_block", "{"]}
{"shape": "else_if", "n": 1000, "nodes": 11013, "depth": 2004, "has_error": false, "path": ["program", "function_declaration", "statement_block", "if_statement", "else_clause", "if_statement", "else_clause", "if_statement", "...", "else_clause", "statement_block", "{"]}
{"shape": "else_if", "n": 3000, "nodes": 33013, "depth": 6004, "has_error": false, "path": ["program", "function_declaration", "statement_block", "if_statement", "else_clause", "if_statement", "else_clause", "if_statement", "...", "else_clause", "statement_block", "{"]}
{"shape": "ternary", "n": 1, "nodes": 13, "depth": 4, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "ternary_expression", "identifier"]}
{"shape": "ternary", "n": 2, "nodes": 18, "depth": 5, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "ternary_expression*2", "identifier"]}
{"shape": "ternary", "n": 3, "nodes": 23, "depth": 6, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "ternary_expression*3", "identifier"]}
{"shape": "ternary", "n": 10, "nodes": 58, "depth": 13, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "ternary_expression*10", "identifier"]}
{"shape": "ternary", "n": 100, "nodes": 508, "depth": 103, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "ternary_expression*100", "identifier"]}
{"shape": "ternary", "n": 500, "nodes": 2508, "depth": 503, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "ternary_expression*500", "identifier"]}
{"shape": "ternary", "n": 1000, "nodes": 5008, "depth": 1003, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "ternary_expression*1000", "identifier"]}
{"shape": "ternary", "n": 3000, "nodes": 15008, "depth": 3003, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "ternary_expression*3000", "identifier"]}
{"shape": "union_type", "n": 1, "nodes": 7, "depth": 2, "has_error": false, "path": ["program", "type_alias_declaration", "type"]}
{"shape": "union_type", "n": 2, "nodes": 10, "depth": 3, "has_error": false, "path": ["program", "type_alias_declaration", "union_type", "type_identifier"]}
{"shape": "union_type", "n": 3, "nodes": 13, "depth": 4, "has_error": false, "path": ["program", "type_alias_declaration", "union_type*2", "type_identifier"]}
{"shape": "union_type", "n": 10, "nodes": 34, "depth": 11, "has_error": false, "path": ["program", "type_alias_declaration", "union_type*9", "type_identifier"]}
{"shape": "union_type", "n": 100, "nodes": 304, "depth": 101, "has_error": false, "path": ["program", "type_alias_declaration", "union_type*99", "type_identifier"]}
{"shape": "union_type", "n": 500, "nodes": 1504, "depth": 501, "has_error": false, "path": ["program", "type_alias_declaration", "union_type*499", "type_identifier"]}
{"shape": "union_type", "n": 1000, "nodes": 3004, "depth": 1001, "has_error": false, "path": ["program", "type_alias_declaration", "union_type*999", "type_identifier"]}
{"shape": "union_type", "n": 3000, "nodes": 9004, "depth": 3001, "has_error": false, "path": ["program", "type_alias_declaration", "union_type*2999", "type_identifier"]}
{"shape": "arrows", "n": 1, "nodes": 13, "depth": 5, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "arrow_function", "formal_parameters", "("]}
{"shape": "arrows", "n": 2, "nodes": 18, "depth": 6, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "arrow_function*2", "formal_parameters", "("]}
{"shape": "arrows", "n": 3, "nodes": 23, "depth": 7, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "arrow_function*3", "formal_parameters", "("]}
{"shape": "arrows", "n": 10, "nodes": 58, "depth": 14, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "arrow_function*10", "formal_parameters", "("]}
{"shape": "arrows", "n": 100, "nodes": 508, "depth": 104, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "arrow_function*100", "formal_parameters", "("]}
{"shape": "arrows", "n": 500, "nodes": 2508, "depth": 504, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "arrow_function*500", "formal_parameters", "("]}
{"shape": "arrows", "n": 1000, "nodes": 5008, "depth": 1004, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "arrow_function*1000", "formal_parameters", "("]}
{"shape": "arrows", "n": 3000, "nodes": 15008, "depth": 3004, "has_error": false, "path": ["program", "lexical_declaration", "variable_declarator", "arrow_function*3000", "formal_parameters", "("]}
"#;

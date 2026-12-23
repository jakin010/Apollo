//! The `protobuf` blocks of `docs/*.md` and the headings of the gRPC page
//! against the compiled schema: every message, enum and service a block shows
//! has the schema's names, numbers and types, and what it leaves out is marked
//! with a `// ...` comment.

use std::collections::BTreeMap;

use apollo_domain::testing::{DocsBlock, DocsPage};
use apollo_proto::{
    BLOCKLIST_DESCRIPTOR_SET, CATALOG_DESCRIPTOR_SET, TASKS_DESCRIPTOR_SET, WEBHOOK_DESCRIPTOR_SET,
};
use prost::Message;
use prost_types::field_descriptor_proto::{Label, Type};
use prost_types::{DescriptorProto, FieldDescriptorProto, FileDescriptorSet};

/// The members of a message, enum or service, each by name with what it is:
/// a field's type, number and `oneof`, an enum value's number, an rpc's types.
type Members = BTreeMap<String, String>;

/// A message, enum or service, by its kind and name: `message Task`.
type Definitions = BTreeMap<String, Members>;

/// What the descriptor sets define in `apollo.v1`.
struct Schema(Definitions);

impl Schema {
    fn all() -> Self {
        Self::new(&[
            TASKS_DESCRIPTOR_SET,
            CATALOG_DESCRIPTOR_SET,
            BLOCKLIST_DESCRIPTOR_SET,
            WEBHOOK_DESCRIPTOR_SET,
        ])
    }

    fn new(descriptor_sets: &[&[u8]]) -> Self {
        let mut definitions = Definitions::new();
        let files = descriptor_sets.iter().flat_map(|bytes| {
            FileDescriptorSet::decode(*bytes)
                .expect("a descriptor set should decode")
                .file
        });
        for file in files.filter(|file| file.package() == "apollo.v1") {
            for message in &file.message_type {
                let fields = message.field.iter();
                let fields = fields.map(|field| (field.name().into(), Self::field(message, field)));
                definitions.insert(format!("message {}", message.name()), fields.collect());
            }
            for values in &file.enum_type {
                let of_enum = values.value.iter();
                let of_enum = of_enum.map(|v| (v.name().into(), format!("= {}", v.number())));
                definitions.insert(format!("enum {}", values.name()), of_enum.collect());
            }
            for service in &file.service {
                let rpcs = service.method.iter().map(|rpc| {
                    let input = Self::streamed(rpc.input_type(), rpc.client_streaming());
                    let output = Self::streamed(rpc.output_type(), rpc.server_streaming());
                    (rpc.name().into(), format!("({input}) → {output}"))
                });
                definitions.insert(format!("service {}", service.name()), rpcs.collect());
            }
        }
        Self(definitions)
    }

    fn field(message: &DescriptorProto, field: &FieldDescriptorProto) -> String {
        let entry = message.nested_type.iter().find(|nested| {
            field.type_name().rsplit('.').next() == Some(nested.name())
                && nested
                    .options
                    .as_ref()
                    .is_some_and(prost_types::MessageOptions::map_entry)
        });
        let ty = match entry.map(|entry| entry.field.as_slice()) {
            Some([key, value]) => format!("map<{}, {}>", Self::ty(key), Self::ty(value)),
            _ if field.label() == Label::Repeated => format!("repeated {}", Self::ty(field)),
            _ if field.proto3_optional() => format!("optional {}", Self::ty(field)),
            _ => Self::ty(field),
        };
        let oneof = field
            .oneof_index
            .filter(|_| !field.proto3_optional())
            .and_then(|index| message.oneof_decl.get(usize::try_from(index).ok()?))
            .map(|oneof| format!(" in oneof {}", oneof.name()))
            .unwrap_or_default();
        format!("{ty} = {}{oneof}", field.number())
    }

    fn ty(field: &FieldDescriptorProto) -> String {
        match field.r#type() {
            Type::Message | Type::Enum => Self::local(field.type_name()),
            scalar => scalar
                .as_str_name()
                .trim_start_matches("TYPE_")
                .to_lowercase(),
        }
    }

    fn streamed(ty: &str, streaming: bool) -> String {
        let stream = if streaming { "stream " } else { "" };
        format!("{stream}{}", Self::local(ty))
    }

    /// `ty` as a file of the package writes it.
    fn local(ty: &str) -> String {
        let ty = ty.trim_start_matches('.');
        ty.strip_prefix("apollo.v1.").unwrap_or(ty).to_string()
    }

    /// What is wrong with `block`, an empty list when nothing is.
    fn problems(&self, block: &str) -> Vec<String> {
        let shown = match Block::parse(block) {
            Ok(shown) => shown,
            Err(problem) => return vec![problem],
        };
        let mut problems = Vec::new();
        for (name, block) in &shown.0 {
            let Some(real) = self.0.get(name) else {
                problems.push(format!("`{name}` is not in the schema"));
                continue;
            };
            for (member, shown) in &block.members {
                match real.get(member) {
                    None => problems.push(format!("`{name}` has no `{member}`")),
                    Some(real) if real != shown => {
                        problems.push(format!("`{member}` of `{name}` is `{real}`, not `{shown}`"));
                    }
                    Some(_) => {}
                }
            }
            if !block.shortened {
                let left_out = real.keys().filter(|key| !block.members.contains_key(*key));
                problems.extend(left_out.map(|member| {
                    format!("`{name}` leaves out `{member}` without a `// ...` comment")
                }));
            }
        }
        problems
    }
}

#[derive(Default)]
struct Shown {
    members: Members,
    /// It has a `// ...` comment: members are left out.
    shortened: bool,
}

/// The definitions a `protobuf` block shows.
struct Block(BTreeMap<String, Shown>);

/// Stands for a `// ...` comment among the tokens.
const LEFT_OUT: &str = "...";

impl Block {
    fn parse(text: &str) -> Result<Self, String> {
        let tokens = Self::tokens(text);
        let mut rest = tokens.as_slice();
        let mut shown = BTreeMap::new();
        while let Some((kind, after)) = rest.split_first() {
            if kind == LEFT_OUT {
                rest = after;
                continue;
            }
            let [name, open, body @ ..] = after else {
                return Err(format!("the block ends after `{kind}`"));
            };
            if !["message", "enum", "service"].contains(&kind.as_str()) || open != "{" {
                return Err(format!("`{kind} {name} {open}` starts no definition"));
            }
            let definition = format!("{kind} {name}");
            let mut found = Shown::default();
            rest = Self::body(&definition, kind, body, &mut found)?;
            if shown.insert(definition.clone(), found).is_some() {
                return Err(format!("`{definition}` is in the block twice"));
            }
        }
        Ok(Self(shown))
    }

    /// Reads the members of `definition` up to its closing brace; what follows
    /// it.
    fn body<'a>(
        definition: &str, kind: &str, mut rest: &'a [String], found: &mut Shown,
    ) -> Result<&'a [String], String> {
        let mut oneof = None;
        loop {
            match rest {
                [] => return Err(format!("`{definition}` has no closing brace")),
                [end, after @ ..] if end == "}" => {
                    rest = after;
                    if oneof.take().is_none() {
                        return Ok(rest);
                    }
                }
                [mark, after @ ..] if mark == LEFT_OUT => {
                    found.shortened = true;
                    rest = after;
                }
                [word, name, open, after @ ..] if word == "oneof" && open == "{" => {
                    oneof = Some(name);
                    rest = after;
                }
                _ => {
                    let end = rest.iter().position(|token| token == ";");
                    let end = end.ok_or(format!("a member of `{definition}` has no `;`"))?;
                    let (name, mut member) = Self::member(kind, &rest[..end])
                        .ok_or(format!("`{}` in `{definition}`", rest[..end].join(" ")))?;
                    if let Some(oneof) = oneof {
                        member = format!("{member} in oneof {oneof}");
                    }
                    if found.members.insert(name.clone(), member).is_some() {
                        return Err(format!("`{definition}` shows `{name}` twice"));
                    }
                    rest = &rest[end + 1..];
                }
            }
        }
    }

    /// The name of the member `tokens` declare and what it is, as [`Members`]
    /// has it.
    fn member(kind: &str, tokens: &[String]) -> Option<(String, String)> {
        let tokens: Vec<&str> = tokens.iter().map(String::as_str).collect();
        match (kind, tokens.as_slice()) {
            ("service", ["rpc", name, "(", input @ .., ")"]) => {
                let split = input.iter().position(|token| *token == ")")?;
                let (input, output) = input.split_at(split);
                let [")", "returns", "(", output @ ..] = output else {
                    return None;
                };
                let member = format!("({}) → {}", input.join(" "), output.join(" "));
                Some(((*name).into(), member))
            }
            ("enum", [name, "=", number]) => Some(((*name).into(), format!("= {number}"))),
            ("message", ["map", "<", key, ",", value, ">", name, "=", number]) => {
                Some(((*name).into(), format!("map<{key}, {value}> = {number}")))
            }
            ("message", [ty @ .., name, "=", number]) if !ty.is_empty() => {
                Some(((*name).into(), format!("{} = {number}", ty.join(" "))))
            }
            _ => None,
        }
    }

    fn tokens(text: &str) -> Vec<String> {
        let mut tokens = Vec::new();
        for line in text.lines() {
            let (code, comment) = line.split_once("//").unwrap_or((line, ""));
            let mut word = String::new();
            for c in code.chars() {
                if c.is_alphanumeric() || c == '_' || c == '.' {
                    word.push(c);
                    continue;
                }
                if !word.is_empty() {
                    tokens.push(std::mem::take(&mut word));
                }
                if !c.is_whitespace() {
                    tokens.push(c.into());
                }
            }
            if !word.is_empty() {
                tokens.push(word);
            }
            if comment.trim_start().starts_with(LEFT_OUT) {
                tokens.push(LEFT_OUT.into());
            }
        }
        tokens
    }
}

/// The rpcs the headings of `page` below the heading `service` name, as the
/// schema has them.
fn rpc_headings(page: &DocsPage, service: &str) -> Members {
    let title = format!("## `{service}`");
    let lines = page.text.lines().skip_while(|line| *line != title).skip(1);
    lines
        .take_while(|line| !line.starts_with("## "))
        .filter_map(|line| line.strip_prefix("### `")?.strip_suffix('`'))
        .filter_map(|rpc| rpc.split_once('('))
        .map(|(name, types)| (name.into(), format!("({types}")))
        .collect()
}

#[test]
fn every_protobuf_block_of_the_docs_matches_the_schema() {
    let schema = Schema::all();
    let mut blocks = 0;
    let mut problems = Vec::new();
    for page in DocsPage::all() {
        for block in page.blocks("protobuf") {
            blocks += 1;
            let found = schema.problems(&block.text).into_iter();
            problems.extend(found.map(|p| format!("docs/{}:{}: {p}", page.name, block.line)));
        }
    }
    assert!(blocks > 0, "no block was found");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_grpc_page_shows_every_message_and_enum_of_tasks_and_catalog() {
    let blocks = DocsPage::read("grpc-api.md").blocks("protobuf");
    let shown: Vec<Block> = blocks
        .iter()
        .map(|DocsBlock { line, text }| {
            Block::parse(text).unwrap_or_else(|e| panic!("line {line}: {e}"))
        })
        .collect();
    let schema = Schema::new(&[TASKS_DESCRIPTOR_SET, CATALOG_DESCRIPTOR_SET]);
    let missing: Vec<&String> = schema
        .0
        .keys()
        .filter(|name| !name.starts_with("service "))
        .filter(|name| !shown.iter().any(|block| block.0.contains_key(*name)))
        .collect();
    assert!(missing.is_empty(), "not on the page: {missing:?}");
}

#[test]
fn the_grpc_page_has_a_heading_for_every_rpc_of_tasks_and_catalog() {
    let page = DocsPage::read("grpc-api.md");
    let schema = Schema::all();
    for service in ["Tasks", "Catalog"] {
        let rpcs = &schema.0[&format!("service {service}")];
        assert_eq!(&rpc_headings(&page, service), rpcs, "{service}");
    }
}

#[test]
fn a_block_that_differs_from_the_schema_is_refused() {
    let schema = Schema::all();
    let cases = [
        (
            "message SubjectField { string name = 1; string text = 2; }",
            None,
        ),
        (
            "message SubjectField { string name = 1; string text = 3; }",
            Some("`text` of `message SubjectField` is `string = 2`, not `string = 3`"),
        ),
        (
            "message SubjectField { string name = 1; bytes text = 2; }",
            Some("`text` of `message SubjectField` is `string = 2`, not `bytes = 2`"),
        ),
        (
            "message SubjectField { string name = 1; string body = 2; // ...\n}",
            Some("`message SubjectField` has no `body`"),
        ),
        (
            "message SubjectField { string name = 1; } // the text is left out",
            Some("`message SubjectField` leaves out `text` without a `// ...` comment"),
        ),
        (
            "message SubjectField {\n  string name = 1;\n  // ...\n}",
            None,
        ),
        (
            "message Subject { string name = 1; }",
            Some("`message Subject` is not in the schema"),
        ),
        (
            "message JudgeRequest { map<string, string> attributes = 5; // ...\n}",
            Some(
                "`attributes` of `message JudgeRequest` is `map<string, AttributeValue> = 5`, \
                 not `map<string, string> = 5`",
            ),
        ),
        (
            "message ReviewLabel { double start = 6; // ...\n}",
            Some("`start` of `message ReviewLabel` is `optional double = 6`, not `double = 6`"),
        ),
        (
            "message UnitRef { string field = 1; oneof kind { string part_id = 2; } }",
            Some("`field` of `message UnitRef` is `string = 1 in oneof kind`, not `string = 1`"),
        ),
        (
            "enum TaskKind { TASK_KIND_UNSPECIFIED = 0; TASK_KIND_CLASSIFY = 1; TASK_KIND_JUDGE = 3; }",
            Some("`TASK_KIND_JUDGE` of `enum TaskKind` is `= 2`, not `= 3`"),
        ),
        (
            "enum TaskKind { TASK_KIND_UNSPECIFIED = 0; TASK_KIND_CLASSIFY = 1; }",
            Some("`enum TaskKind` leaves out `TASK_KIND_JUDGE` without a `// ...` comment"),
        ),
        (
            "service Webhook { rpc Notify (stream TaskEvent) returns (Ack); }",
            Some(
                "`Notify` of `service Webhook` is `(TaskEvent) → Ack`, not `(stream TaskEvent) → Ack`",
            ),
        ),
        (
            "message SubjectField { string name = 1; string text = 2;",
            Some("`message SubjectField` has no closing brace"),
        ),
    ];
    for (block, problem) in cases {
        let expected: Vec<&str> = problem.into_iter().collect();
        assert_eq!(schema.problems(block), expected, "{block}");
    }
}

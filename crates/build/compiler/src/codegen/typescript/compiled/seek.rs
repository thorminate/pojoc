use super::super::literals::string_literal;
use super::super::plan::{FieldPlan, TsDefault, WireType};
use super::access::Access;
use super::records::bitmap;
use super::{Op, Program, RuntimeProfile, call, emit_call, literal, put};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

const SEEK_ERR: &str = "  return invalid(`Unknown seekable Pojoc path ${path}`);\n}";

#[derive(Clone, Copy)]
struct Position {
    layout: usize,
    index: usize,
}

enum Leaf<'a> {
    Default(&'a TsDefault),
    Read { position: Position, validate_source: bool, convert_from: Option<&'a WireType> },
}

struct Route<'a> {
    prefix: Vec<Position>,
    leaf: Leaf<'a>,
    target: &'a FieldPlan,
    validate_target: bool,
}

fn seek_needs_table(ty: &WireType) -> bool {
    match ty {
        WireType::Primitive(s) => *s == "intern",
        WireType::Optional(i) | WireType::Constraint { inner: i, .. } | WireType::Boxed(i) | WireType::Array { item: i, .. } => {
            seek_needs_table(i)
        }
        WireType::Record { .. } | WireType::Union { .. } | WireType::Map { .. } | WireType::Tuple(_) => true,
        _ => false,
    }
}

impl<'a> Program<'a> {
    pub(super) fn emit_seek(&mut self, out: &mut String, current: usize, intern: bool, compact: bool) {
        let mut paths = Vec::new();
        self.collect_seek_paths(current, &mut BTreeSet::new(), &mut Vec::new(), &mut paths);
        if paths.is_empty() {
            return put!(out, "\nexport function seek(_input: Input, path: string): never {{\n{SEEK_ERR}");
        }
        out.push_str("\nexport function seek<K extends keyof __Current & string>(\n  input: Input,\n  path: K,\n): __Current[K];\nexport function seek(input: Input, path: string): unknown;\nexport function seek(input: Input, path: string): unknown {\n");
        let scope = self.layouts[current].scope;
        let current_cases: Vec<_> = paths
            .iter()
            .map(|(p, fs)| {
                let route = self.seek_route(current, current, fs).unwrap();
                (p.clone(), self.emit_seek_reader(scope, &route, true, intern))
            })
            .collect();
        let versions: Vec<_> = self.roots.iter().filter_map(|(&(s, v), &l)| (s == scope && l != current).then_some((v, l))).collect();
        if versions.is_empty()
            && let [(path, reader)] = current_cases.as_slice()
        {
            put!(out, "  const r = __openFrame(input);\n  switch (path) {{\n    case {}:", string_literal(path));
            call!(out, 6, format!("return {reader}"); "r");
            return put!(out, "  }}\n{SEEK_ERR}");
        }
        let (mut aliases, mut hist, mut fallback) = (Vec::new(), BTreeMap::<_, Vec<u64>>::new(), false);
        for (ver, old) in versions {
            let old_intern = self.root(scope, ver).intern;
            if old_intern == intern && self.seek_equivalent(old, current) {
                aliases.push(ver);
            } else if compact {
                fallback = true;
            } else {
                let cases: Vec<_> = paths
                    .iter()
                    .filter_map(|(p, fs)| {
                        Some((p.clone(), self.emit_seek_reader(scope, &self.seek_route(old, current, fs)?, false, old_intern)))
                    })
                    .collect();
                fallback |= cases.len() < paths.len();
                if !cases.is_empty() {
                    hist.entry(cases).or_default().push(ver);
                }
            }
        }
        let emit_cases = |out: &mut String, cases: &[(String, String)]| {
            out.push_str("      switch (path) {\n");
            for (p, r) in cases {
                put!(out, "        case {}:", string_literal(p));
                call!(out, 10, format!("return {r}"); "r");
            }
            out.push_str("      }\n      break;\n");
        };
        out.push_str("  const r = __openFrame(input);\n  switch (r.version) {\n    case version:\n");
        for v in aliases {
            put!(out, "    case {v}n:");
        }
        emit_cases(out, &current_cases);
        for (cases, vers) in hist {
            for v in vers {
                put!(out, "    case {v}n:");
            }
            emit_cases(out, &cases);
        }
        out.push_str("  }\n");
        if fallback {
            out.push_str("  switch (path) {\n");
            for (i, (p, _)) in paths.iter().enumerate() {
                put!(out, "    case {}:{}", string_literal(p), if i + 1 == paths.len() { " {" } else { "" });
            }
            out.push_str("      let value: unknown = __decodeFrame(r);\n      for (const name of path.split(\".\")) value = object(value)[name];\n      return value;\n    }\n  }\n");
        }
        out.push_str(SEEK_ERR);
    }

    fn seek_equivalent(&self, old: usize, current: usize) -> bool {
        let (a, b) = (self.layouts[old].fields, self.layouts[current].fields);
        a.len() == b.len()
            && a.iter().zip(b).all(|(x, y)| x.id == y.id && x.name == y.name && x.ty == y.ty && x.tail == y.tail && !x.cast && !y.cast)
    }

    fn collect_seek_paths(
        &self,
        layout: usize,
        visiting: &mut BTreeSet<usize>,
        path: &mut Vec<&'a FieldPlan>,
        paths: &mut Vec<(String, Vec<&'a FieldPlan>)>,
    ) {
        if !visiting.insert(layout) {
            return;
        }
        for f in self.layouts[layout].fields.iter().filter(|f| f.seek) {
            path.push(f);
            paths.push((path.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join("."), path.clone()));
            if let WireType::Record { current, .. } = &f.ty
                && !f.lazy
            {
                self.collect_seek_paths(self.record_id(self.layouts[layout].scope, current), visiting, path, paths);
            }
            path.pop();
        }
        visiting.remove(&layout);
    }

    fn seek_route(&self, old: usize, current: usize, path: &[&'a FieldPlan]) -> Option<Route<'a>> {
        let scope = self.layouts[old].scope;
        let (mut wire, mut checks, mut prefix) = (old, false, Vec::new());
        for (depth, &target) in path.iter().enumerate() {
            let (last, validate_target) = (depth + 1 == path.len(), depth == 0 && self.layouts[current].root);
            let fields = self.layouts[wire].fields;
            let pos = fields.iter().position(|f| f.id == target.id);
            let supplied = match pos.map(|i| &fields[i]) {
                None => Some(&target.default),
                Some(f) if f.cast && target.lazy => Some(&TsDefault::Null),
                _ => None,
            };
            if let Some(sup) = supplied {
                return last.then_some(Route { prefix, leaf: Leaf::Default(sup), target, validate_target });
            }
            let index = pos?;
            let src = &fields[index];
            let position = Position { layout: wire, index };
            if last {
                return Some(Route {
                    prefix,
                    leaf: Leaf::Read {
                        position,
                        validate_source: checks,
                        convert_from: (src.cast || src.ty != target.ty).then_some(&src.ty),
                    },
                    target,
                    validate_target,
                });
            }
            let WireType::Record { wire: wk, current: ck } = &src.ty else {
                return None;
            };
            if src.lazy {
                return None;
            }
            prefix.push(position);
            wire = self.record_id(scope, wk);
            checks = wk == ck;
        }
        None
    }

    fn emit_seek_reader(&mut self, scope: usize, route: &Route<'a>, current: bool, intern: bool) -> String {
        let mut body = String::new();
        let needs_table = match route.leaf {
            Leaf::Default(_) => false,
            Leaf::Read { position, .. } => seek_needs_table(&self.layouts[position.layout].fields[position.index].ty),
        };
        if intern {
            if needs_table {
                put!(&mut body, "  const table = {}(r);", self.use_symbol("readTableOffsets"));
            } else {
                self.use_symbol("skipTable");
                body.push_str("  skipTable(r);\n");
            }
        }
        for &pos in &route.prefix {
            put!(&mut body, "  {}(r);", self.emit_seek_position(pos));
        }
        let target_ty = &route.target.ty;
        let value = match route.leaf {
            Leaf::Default(sup) => {
                put!(&mut body, "  const value = {};", self.default_expr(scope, target_ty, sup));
                "value"
            }
            Leaf::Read { position, validate_source, convert_from } => {
                let access = Access::new(self.layouts[position.layout].fields);
                let field = &access.fields[position.index];
                if current && let Some(&off) = access.offsets.get(position.index) {
                    self.use_symbol("takeBytes");
                    let h = bitmap(&access.fields);
                    put!(&mut body, "  const p0 = takeBytes(r, {});", h + access.width);
                    self.emit_fixed(&mut body, field.ty, 0, 0, h + off);
                    "v0"
                } else {
                    let bounded = self.layouts[position.layout].root;
                    let (reader, mut args) = if self.profile == RuntimeProfile::Bun && intern && field.ty.is_primitive("intern") {
                        (self.use_symbol("readSeekInternBun").into(), self.read_args(field.ty))
                    } else {
                        self.member_reader(scope, field, bounded, field.spec.cast)
                    };
                    if args.len() == 2 && !(intern && needs_table) {
                        self.use_symbol("emptyTable");
                        args = &["r", "emptyTable"];
                    }
                    let adv = self.emit_seek_position(position);
                    let ind = if let Some(bit) = field.bit {
                        self.use_symbol("hasField");
                        put!(&mut body, "  const header = {adv}(r);\n  let source: unknown = null;\n  if (hasField(r, header, {bit})) {{");
                        emit_call(&mut body, 4, &format!("source = {reader}"), args);
                        4
                    } else {
                        put!(&mut body, "  {adv}(r);");
                        emit_call(&mut body, 2, &format!("const source = {reader}"), args);
                        2
                    };
                    if validate_source {
                        self.validate(&mut body, ind, field.ty, "source", &literal(field.spec));
                    }
                    if field.bit.is_some() {
                        body.push_str("  }\n");
                    }
                    if let Some(from) = convert_from {
                        put!(&mut body, "  const value = {}(source);", self.adapt(scope, from, target_ty, false));
                        "value"
                    } else {
                        "source"
                    }
                }
            }
        };
        if route.validate_target {
            self.validate(&mut body, 2, target_ty, value, &literal(route.target));
        }
        put!(&mut body, "  return {value};");
        self.define(Op::Read, scope, format!("seek-read:{body}"), "__seekRead", "(r: Cursor): unknown", |_, out| out.push_str(&body))
    }

    fn emit_seek_position(&mut self, pos: Position) -> String {
        let (scope, access) = (self.layouts[pos.layout].scope, Access::new(self.layouts[pos.layout].fields));
        let header = bitmap(&access.fields);
        self.define(
            Op::Skip,
            scope,
            format!("seek-position:{}:{}", pos.layout, pos.index),
            "__seekPosition",
            "(r: Cursor): number",
            |p, out| {
                if header == 0 {
                    out.push_str("  const header = r.pos;\n");
                } else {
                    p.use_symbol("takeBytes");
                    put!(out, "  const header = takeBytes(r, {header});");
                }
                let fixed = access.offsets.len().min(pos.index);
                let width = if fixed == access.offsets.len() { access.width } else { access.offsets[fixed] };
                if width > 0 {
                    p.use_symbol("takeBytes");
                    put!(out, "  takeBytes(r, {width});");
                }
                for f in &access.fields[fixed..pos.index] {
                    p.skip_member(out, 2, scope, f, false);
                }
                out.push_str("  return header;\n");
            },
        )
    }
}

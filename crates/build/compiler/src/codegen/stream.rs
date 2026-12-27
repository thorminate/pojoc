use super::{Gen, is_fixed_wire_field, ln, optional_count, version_uses_intern, wire_fixed_size};
use crate::core::types::{ResolvedTypeRef, is_bulk_castable_scalar, normalize_type};
use crate::schema::ir::ir_types::{FieldId, ResolvedSchema};
use crate::schema::ir::layout::Tail;
use crate::schema::ir::lineage::{FieldLineage, FieldMapping, VersionLineage};

fn array_element(ty: &ResolvedTypeRef) -> Option<&str> {
    match ty {
        ResolvedTypeRef::Array(i) => match i.as_ref() {
            ResolvedTypeRef::Scalar(id) if is_bulk_castable_scalar(&id.name) => Some(normalize_type(&id.name)),
            _ => None,
        },
        _ => None,
    }
}

fn byte_array_layout<'a>(schema: &ResolvedSchema, v: &'a VersionLineage) -> Option<(&'a FieldLineage, usize)> {
    let (tail, prefix) = v.fields.split_last()?;
    if array_element(&tail.source_ty) != Some("u8") || version_uses_intern(schema, &v.fields) {
        return None;
    }
    let plen =
        prefix.iter().try_fold(0usize, |a, f| is_fixed_wire_field(f).then(|| a.checked_add(wire_fixed_size(&f.source_ty)?)).flatten())?;
    Some((tail, plen))
}

#[derive(Clone, Copy)]
enum Span {
    Fixed(usize),
    LengthPrefixed(usize),
    BoundedArray(usize),
    Varint,
}
struct FieldStep<'a> {
    field: &'a FieldLineage,
    presence_bit: Option<usize>,
    span: Span,
    array: bool,
}
struct Layout<'a> {
    fields: Vec<FieldStep<'a>>,
    interned: bool,
    presence_bytes: usize,
}
struct ForwardedArray {
    id: FieldId,
    lazy: bool,
    folded: bool,
}

impl<'a> Layout<'a> {
    fn new(schema: &ResolvedSchema, v: &'a VersionLineage) -> Self {
        let (mut next_bit, mut fields) = (0, Vec::new());
        for (i, field) in v.fields.iter().enumerate() {
            let (ty, presence_bit) = match &field.source_ty {
                ResolvedTypeRef::Optional(inner) => {
                    let b = next_bit;
                    next_bit += 1;
                    (inner.as_ref(), Some(b))
                }
                t => (t, None),
            };
            let step = if v.tail.is_some() && i + 1 == v.fields.len() {
                match v.tail {
                    Some(Tail::FixedItems(w)) if array_element(ty).is_some() => Some((Span::BoundedArray(w as usize), true)),
                    _ => None,
                }
            } else if is_fixed_wire_field(field) {
                wire_fixed_size(ty).map(|w| (Span::Fixed(w), false))
            } else {
                match ty {
                    ResolvedTypeRef::Scalar(id) => match normalize_type(&id.name) {
                        "string" => Some((Span::LengthPrefixed(1), false)),
                        "varint32" | "varint64" => Some((Span::Varint, false)),
                        _ => None,
                    },
                    ResolvedTypeRef::Interned(_) => Some((Span::Varint, false)),
                    ResolvedTypeRef::Array(inner) if array_element(ty).is_some() => {
                        wire_fixed_size(inner).map(|w| (Span::LengthPrefixed(w), true))
                    }
                    _ => None,
                }
            };
            let Some((span, array)) = step else { break };
            fields.push(FieldStep { field, presence_bit, span, array });
        }
        Self {
            fields,
            interned: version_uses_intern(schema, &v.fields),
            presence_bytes: optional_count(v.fields.iter().map(|f| &f.source_ty)).div_ceil(8),
        }
    }

    fn emit(&self, arrays: &[ForwardedArray], g: &mut Gen<'_>) {
        let last = self.fields.iter().rposition(|s| arrays.iter().any(|a| a.id == s.field.field_id)).unwrap();
        g.sc_end(format_args!("stream::HybridLayout {{ interned: {}, presence_bytes: {}, steps: &[", self.interned, self.presence_bytes), "] },", |g| {
            for s in &self.fields[..=last] {
                let l = match s.span {
                    Span::Fixed(n) => format!("stream::StreamSpan::Fixed({n})"),
                    Span::Varint => "stream::StreamSpan::Varint".into(),
                    Span::LengthPrefixed(w) | Span::BoundedArray(w) => {
                        let folded = matches!(s.span, Span::BoundedArray(_));
                        match arrays.iter().enumerate().find(|(_, a)| a.id == s.field.field_id) {
                            Some((slot, a)) => format!("stream::StreamSpan::Array {{ slot: {slot}, width: {w}, folded: {folded}, reply_folded: {}, preserve_prefix: {} }}", a.folded, a.lazy),
                            None => format!("stream::StreamSpan::LengthPrefixed({w})"),
                        }
                    }
                };
                ln!(g, "({:?}, {l}),", s.presence_bit);
            }
        });
    }
}

fn can_forward(src: &FieldStep<'_>, dst: &FieldStep<'_>) -> bool {
    if !src.array || src.field.field_id != dst.field.field_id {
        return false;
    }
    match &src.field.mapping {
        FieldMapping::PassThrough { .. } => true,
        FieldMapping::Cast { from, to, .. } if !dst.field.lazy => {
            let (f, t) = match (from, to) {
                (ResolvedTypeRef::Optional(f), ResolvedTypeRef::Optional(t)) => (f.as_ref(), t.as_ref()),
                _ => (from, to),
            };
            array_element(f).is_some_and(|e| Some(e) == array_element(t))
        }
        _ => false,
    }
}

impl Gen<'_> {
    pub(super) fn emit_serve(&mut self) {
        let q = if self.ctx.fallible_encode(&self.schema.name_hint) { "?" } else { "" };
        let latest = self.schema.lineage.versions.last().unwrap();
        let latest_tail = byte_array_layout(self.schema, latest).map(|(t, _)| t);
        let versions: Vec<_> = self
            .schema
            .lineage
            .versions
            .iter()
            .filter_map(|v| {
                let target = latest_tail?;
                let (tail, plen) = byte_array_layout(self.schema, v)?;
                matches!(&tail.mapping, FieldMapping::PassThrough { target_name } if *target_name == target.source_name).then_some((
                    v.version,
                    plen,
                    v.tail.is_some(),
                ))
            })
            .collect();
        let reply = Layout::new(self.schema, latest);
        let hybrid: Vec<_> = self
            .schema
            .lineage
            .versions
            .iter()
            .filter(|v| !versions.iter().any(|&(id, ..)| id == v.version))
            .filter_map(|v| {
                let input = Layout::new(self.schema, v);
                let arrays: Vec<_> = reply
                    .fields
                    .iter()
                    .filter(|t| t.array && input.fields.iter().any(|s| can_forward(s, t)))
                    .map(|t| ForwardedArray { id: t.field.field_id, lazy: t.field.lazy, folded: matches!(t.span, Span::BoundedArray(_)) })
                    .collect();
                (!arrays.is_empty()).then_some((v.version, input, arrays))
            })
            .collect();

        let fallback = "stream::read_buffered_reply(input, payload_len, &mut request, &mut response, transcode)?";
        self.sc("pub fn serve(input: &mut impl std::io::BufRead, output: &mut impl std::io::Write, max_payload_bytes: usize) -> std::io::Result<()> {", |g| {
            g.line("use runtime::stream;\nlet (mut request, mut response) = (Vec::new(), Vec::new());");
            if !versions.is_empty() { ln!(g, "let mut byte_array = stream::ByteArrayStream::new({}, {}, {});", latest.version, latest_tail.is_some_and(|t| t.lazy), latest.tail.is_some()); }
            if !hybrid.is_empty() { g.line("let mut hybrid = stream::HybridStream::default();"); }
            g.sc_end("stream::serve_frames(input, output, max_payload_bytes, fixed_payload_size, |input, output, version, payload_len| {", "})", |g| {
                ln!(g, "let transcode = |payload: &[u8], reply: &mut Vec<u8>| {{ let value = decode_payload(version, payload)?; encode_for_version(reply, &value, {}) }};", latest.version);
                if versions.is_empty() && hybrid.is_empty() {
                    ln!(g, "let reply_len = {fallback};\noutput.write_all(&response[..reply_len])");
                } else {
                    g.sc_end("let reply_len = match version {", "};", |g| {
                        for &(v, plen, folded) in &versions {
                            ln!(g, "{v} if payload_len >= {} => Some(byte_array.read_reply(input, payload_len, {plen}, {folded}, &mut response, |prefix, header| {{ let value = decode_v{v}(prefix, &mut 0)?; encode_v{}(header, &value){q}; Ok(()) }})?),", plen + usize::from(!folded), latest.version);
                        }
                        for (v, input, arrays) in &hybrid {
                            g.sc_end(format_args!("{v} if payload_len >= stream::HYBRID_MIN_PAYLOAD_BYTES => {{\n    hybrid.read_reply(input, output, payload_len, &mut response, &["), "    ], transcode)?;\n    None\n},", |g| {
                                g.indent();
                                input.emit(arrays, g);
                                reply.emit(arrays, g);
                                g.dedent();
                            });
                        }
                        ln!(g, "_ => Some({fallback}),");
                    });
                    g.line("if let Some(reply_len) = reply_len { output.write_all(&response[..reply_len])?; }\nOk(())");
                }
            });
        });
        let (root, lt) = (&self.schema.name_hint, if self.ctx.borrows_input(&self.schema.name_hint) { "<'_>" } else { "" });
        ln!(
            self,
            "\npub fn serve_decode(input: &mut impl std::io::BufRead, max_payload_bytes: usize, mut visit: impl FnMut({root}{lt}) -> std::io::Result<()>) -> std::io::Result<()> {{\n    use runtime::stream;\n    stream::visit_payloads(input, max_payload_bytes, fixed_payload_size, |v, p| visit(decode_payload(v, p).map_err(stream::codec_error)?))\n}}"
        );
    }
}

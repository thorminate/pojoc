mod completion;
mod definition;
mod hover;

use crate::completion::{SchemaIndex, completions_for_position};
use crate::definition::{DefIndex, definition_for_position, document_links_for_doc};
use crate::hover::hover_for_position;
use lsp_server::*;
use lsp_types::*;
use pojoc_compiler::schema::analyzer::SchemaAnalyzer;
use pojoc_compiler::schema::ir::ir_types::ResolvedSchema;
use pojoc_compiler::schema::{
    AnalysisError, ImportOrchestrator, IndexableError, Lexer, LineIndex, ParseError, Parser, Position as SchemaPosition, SchemaAst,
    SchemaError, Span,
};
use std::collections::HashMap;
use std::error::Error;
use std::path::{Path, PathBuf};

type DynResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

#[derive(Default)]
pub(crate) struct DocumentState {
    text: String,
    index: SchemaIndex,
    pub(crate) defs: DefIndex,
    last_resolved: Option<ResolvedSchema>,
}

fn main() -> DynResult {
    let (conn, io_threads) = Connection::stdio();
    let init_params = conn.initialize(serde_json::to_value(ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        document_link_provider: Some(DocumentLinkOptions { resolve_provider: Some(false), work_done_progress_options: Default::default() }),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some([":", "@", "<", "[", "(", "-", "~", ",", "=", " "].map(String::from).to_vec()),
            ..Default::default()
        }),
        ..Default::default()
    })?)?;
    let supports_definition_link = serde_json::from_value::<InitializeParams>(init_params)
        .ok()
        .and_then(|p| p.capabilities.text_document?.definition?.link_support)
        .unwrap_or(false);
    let mut docs: HashMap<String, DocumentState> = HashMap::new();
    for msg in &conn.receiver {
        match msg {
            Message::Request(req) => {
                if conn.handle_shutdown(&req)? {
                    break;
                }
                conn.sender.send(Message::Response(handle_request(req, &docs, supports_definition_link)?))?;
            }
            Message::Notification(n) => match n.method.as_str() {
                "textDocument/didOpen" => match serde_json::from_value::<DidOpenTextDocumentParams>(n.params) {
                    Ok(p) => {
                        if let Err(e) = handle_text_update(&mut docs, p.text_document.uri, p.text_document.text, &conn) {
                            eprintln!("failed to handle didOpen: {e}");
                        }
                    }
                    Err(e) => eprintln!("malformed didOpen params: {e}"),
                },
                "textDocument/didChange" => match serde_json::from_value::<DidChangeTextDocumentParams>(n.params) {
                    Ok(p) => {
                        if let Some(c) = p.content_changes.into_iter().last()
                            && let Err(e) = handle_text_update(&mut docs, p.text_document.uri, c.text, &conn)
                        {
                            eprintln!("failed to handle didChange: {e}");
                        }
                    }
                    Err(e) => eprintln!("malformed didChange params: {e}"),
                },
                "textDocument/didClose" => {
                    if let Ok(p) = serde_json::from_value::<DidCloseTextDocumentParams>(n.params) {
                        docs.remove(p.text_document.uri.as_str());
                    }
                }
                _ => {}
            },
            Message::Response(_) => {}
        }
    }
    io_threads.join()?;
    Ok(())
}

fn handle_request(req: Request, docs: &HashMap<String, DocumentState>, supports_definition_link: bool) -> DynResult<Response> {
    let result = match req.method.as_str() {
        "textDocument/completion" => {
            let items = serde_json::from_value::<CompletionParams>(req.params)
                .ok()
                .and_then(|p| {
                    let uri = &p.text_document_position.text_document.uri;
                    let doc = docs.get(uri.as_str())?;
                    Some(completions_for_position(
                        &doc.text,
                        position_to_offset(&doc.text, p.text_document_position.position),
                        &doc.index,
                        uri_to_path(uri).as_deref(),
                    ))
                })
                .unwrap_or_default();
            serde_json::to_value(CompletionResponse::Array(items))?
        }
        "textDocument/definition" => {
            let def = serde_json::from_value::<GotoDefinitionParams>(req.params).ok().and_then(|p| {
                let pos = p.text_document_position_params;
                let doc = docs.get(pos.text_document.uri.as_str())?;
                let target = definition_for_position(
                    &pos.text_document.uri,
                    &doc.text,
                    position_to_offset(&doc.text, pos.position),
                    &doc.defs,
                    docs,
                )?;
                Some(if supports_definition_link {
                    GotoDefinitionResponse::Link(vec![LocationLink {
                        origin_selection_range: Some(target.origin_range),
                        target_uri: target.uri,
                        target_range: target.range.full,
                        target_selection_range: target.range.selection,
                    }])
                } else {
                    GotoDefinitionResponse::Scalar(Location { uri: target.uri, range: target.range.selection })
                })
            });
            serde_json::to_value(def)?
        }
        "textDocument/documentLink" => {
            let links = serde_json::from_value::<DocumentLinkParams>(req.params)
                .ok()
                .and_then(|p| {
                    let doc = docs.get(p.text_document.uri.as_str())?;
                    Some(document_links_for_doc(&p.text_document.uri, &doc.defs, docs))
                })
                .unwrap_or_default();
            serde_json::to_value(links)?
        }
        "textDocument/hover" => {
            let hover = serde_json::from_value::<HoverParams>(req.params).ok().and_then(|p| {
                let pos = p.text_document_position_params;
                let doc = docs.get(pos.text_document.uri.as_str())?;
                let (value, start, end) =
                    hover_for_position(&doc.text, position_to_offset(&doc.text, pos.position), &doc.index, doc.last_resolved.as_ref())?;
                let li = LineIndex::new(&doc.text);
                Some(Hover {
                    contents: HoverContents::Markup(MarkupContent { kind: MarkupKind::Markdown, value }),
                    range: Some(Range { start: to_lsp_pos(li.position(&doc.text, start)), end: to_lsp_pos(li.position(&doc.text, end)) }),
                })
            });
            serde_json::to_value(hover)?
        }
        other => {
            return Ok(Response::new_err(req.id, ErrorCode::MethodNotFound as i32, format!("unhandled method: {other}")));
        }
    };
    Ok(Response { id: req.id, response_result: Ok(result) })
}

fn diag(text: &str, li: &LineIndex, span: Span, severity: DiagnosticSeverity, message: String) -> Diagnostic {
    Diagnostic {
        range: Range { start: to_lsp_pos(li.position(text, span.start)), end: to_lsp_pos(li.position(text, span.end)) },
        severity: Some(severity),
        message,
        ..Default::default()
    }
}

fn err_span(err: &SchemaError, text: &str) -> Span {
    match err {
        SchemaError::Lex(e) => e.span(),
        SchemaError::Parse(ParseError::UnexpectedEof) => Span::new(text.len(), text.len()),
        SchemaError::Parse(e) => e.span(),
        SchemaError::Analysis(e) => e.span(),
        SchemaError::Load(e) => e.span(),
    }
}

pub(crate) fn to_lsp_pos(p: SchemaPosition) -> Position {
    Position { line: p.line, character: p.character }
}

fn analyze(ast: &SchemaAst, own_path: Option<&Path>) -> Result<(ResolvedSchema, HashMap<String, Vec<i128>>), SchemaError> {
    let (imports, import_versions) = match own_path {
        Some(p) => {
            let imports = ImportOrchestrator::new().resolve_imports_for(ast, p)?;
            let vers = imports
                .iter()
                .map(|(a, s)| {
                    let mut vs: Vec<_> = s.versions.iter().map(|v| v.version).collect();
                    vs.sort_unstable();
                    (a.clone(), vs)
                })
                .collect();
            (imports, vers)
        }
        None if ast.imports.is_empty() => (HashMap::new(), HashMap::new()),
        None => {
            return Err(SchemaError::Analysis(AnalysisError::ImportNotFound {
                path: "<unsaved document>".into(),
                is_root: false,
                origin: PathBuf::from("<unsaved document>"),
                span: ast.span,
                line: ast.line,
            }));
        }
    };
    let mut ir = SchemaAnalyzer::new(ast, imports);
    ir.run()?;
    Ok((ir.finish()?, import_versions))
}

fn handle_text_update(docs: &mut HashMap<String, DocumentState>, uri: Uri, text: String, conn: &Connection) -> DynResult {
    let own_path = uri_to_path(&uri);
    let doc = docs.entry(uri.as_str().to_owned()).or_default();
    let li = LineIndex::new(&text);
    let parsed =
        Lexer::new(&text).tokenize().map_err(SchemaError::from).and_then(|t| Parser::new(t).parse_schema().map_err(SchemaError::from));
    let diagnostics = match parsed {
        Ok(ast) => {
            let mut index = SchemaIndex::build(&ast);
            doc.defs = DefIndex::build(&ast, &text);
            match analyze(&ast, own_path.as_deref()) {
                Ok((resolved, ivs)) => {
                    index.import_versions = ivs;
                    doc.index = index;
                    let ds =
                        resolved.warnings.iter().map(|w| diag(&text, &li, w.span(), DiagnosticSeverity::WARNING, w.to_string())).collect();
                    doc.last_resolved = Some(resolved);
                    ds
                }
                Err(err) => {
                    index.import_versions = std::mem::take(&mut doc.index.import_versions);
                    doc.index = index;
                    vec![diag(&text, &li, err_span(&err, &text), DiagnosticSeverity::ERROR, err.to_string())]
                }
            }
        }
        Err(err) => vec![diag(&text, &li, err_span(&err, &text), DiagnosticSeverity::ERROR, err.to_string())],
    };
    doc.text = text;
    conn.sender.send(Message::Notification(Notification::new(
        "textDocument/publishDiagnostics".into(),
        PublishDiagnosticsParams { uri, diagnostics, version: None },
    )))?;
    Ok(())
}

pub(crate) fn position_to_offset(text: &str, pos: Position) -> usize {
    let (mut offset, mut lines) = (0usize, text.split('\n'));
    for _ in 0..pos.line {
        match lines.next() {
            Some(l) => offset += l.len() + 1,
            None => return text.len(),
        }
    }
    let (mut utf16, mut bytes) = (0u32, 0usize);
    for c in lines.next().unwrap_or("").chars() {
        if utf16 >= pos.character {
            break;
        }
        utf16 += c.len_utf16() as u32;
        bytes += c.len_utf8();
    }
    offset + bytes
}

pub(crate) fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    url::Url::parse(uri.as_str()).ok()?.to_file_path().ok()
}

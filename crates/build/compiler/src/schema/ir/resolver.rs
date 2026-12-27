use crate::core::types::TypeId;
use crate::schema::ast::{SchemaAst, TypeDefAst, VersionBlockAst};

#[derive(Debug)]
pub struct Resolver<'a> {
    pub ast: &'a SchemaAst,
}

impl<'a> Resolver<'a> {
    pub fn resolve_type(&self, name: &str, version: i128) -> Option<TypeId> {
        self.resolve_type_def(name, version).map(|(_, version)| TypeId { name: name.into(), version })
    }

    pub fn resolve_type_def(&self, name: &str, max_ver: i128) -> Option<(&'a TypeDefAst, i128)> {
        self.ast
            .versions
            .iter()
            .filter(|v| v.version <= max_ver)
            .filter_map(|v| {
                v.blocks.iter().find_map(|b| match b {
                    VersionBlockAst::TypeDef(td) if td.name == name => Some((td, v.version)),
                    _ => None,
                })
            })
            .max_by_key(|(_, ver)| *ver)
    }

    pub fn resolve_type_def_exact(&self, name: &str, ver: i128) -> Option<&'a TypeDefAst> {
        self.ast.versions.iter().find(|v| v.version == ver)?.blocks.iter().find_map(|b| match b {
            VersionBlockAst::TypeDef(td) if td.name == name => Some(td),
            _ => None,
        })
    }
}

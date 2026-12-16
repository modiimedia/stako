use std::collections::HashSet;

use syn::visit::Visit;
use syn::{Attribute, Fields, Meta, Path};

const ALLOWED_DERIVES: [&str; 5] = ["Parser", "Args", "Subcommand", "ValueEnum", "JsonSchema"];

pub type LineColumn = (usize, usize);

pub fn allowed_doc_starts(src: &str) -> HashSet<LineColumn> {
    let mut collector = Collector::default();
    if let Ok(file) = syn::parse_file(src) {
        collector.visit_file(&file);
    }
    collector.starts
}

#[derive(Default)]
struct Collector {
    starts: HashSet<LineColumn>,
}

impl Collector {
    fn allow_docs(&mut self, attrs: &[Attribute]) {
        for attr in attrs {
            if attr.path().is_ident("doc") {
                let start = attr.pound_token.span.start();
                self.starts.insert((start.line, start.column));
            }
        }
    }

    fn allow_fields(&mut self, fields: &Fields) {
        for field in fields {
            self.allow_docs(&field.attrs);
        }
    }
}

impl<'ast> Visit<'ast> for Collector {
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        if derives_allowed(&item.attrs) {
            self.allow_docs(&item.attrs);
            self.allow_fields(&item.fields);
        }
        syn::visit::visit_item_struct(self, item);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        if derives_allowed(&item.attrs) {
            self.allow_docs(&item.attrs);
            for variant in &item.variants {
                self.allow_docs(&variant.attrs);
                self.allow_fields(&variant.fields);
            }
        }
        syn::visit::visit_item_enum(self, item);
    }
}

fn derives_allowed(attrs: &[Attribute]) -> bool {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("derive"))
        .filter_map(|attr| match &attr.meta {
            Meta::List(list) => list
                .parse_args_with(
                    syn::punctuated::Punctuated::<Path, syn::Token![,]>::parse_terminated,
                )
                .ok(),
            _ => None,
        })
        .flatten()
        .any(|path| {
            path.segments.last().is_some_and(|segment| {
                ALLOWED_DERIVES.contains(&segment.ident.to_string().as_str())
            })
        })
}

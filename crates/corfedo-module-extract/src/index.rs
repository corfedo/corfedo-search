//! A build's module index (section 12 of its partition 0) from its modules' evidence, analyzed
//! once with the stemmed code analyzer that also analyzes a module text when it is ranked.
//!
//! Per module the fields hold each distinct analyzed term with its frequency: the surface the
//! repository name, the module path and the file names; the concepts each concept term once;
//! the identifiers the declared-name terms with their counts; the imports the imports and the
//! import terms.
use crate::ModuleMetadata;
use anyhow::Result;
use corfedo_shard::{MODULE_FIELDS, ModuleCategory, ModuleField, ModuleIndexBuilder};
use corfedo_tokenizer::{TextAnalyzer, analyze_each as analyze, build_stemmed_code_analyzer};
use std::collections::HashMap;

/// Writes the module index of a build's modules, added in ascending path order.
pub struct ModuleIndexWriter {
    analyzer: TextAnalyzer,
    /// The repository name's terms with their counts, which every module's surface holds.
    name: Vec<(String, u32)>,
    fields: [HashMap<String, u32>; MODULE_FIELDS],
    builder: ModuleIndexBuilder,
}

impl ModuleIndexWriter {
    /// The index of a repository named `repository_name`, with the distinct terms of its last
    /// name segment and of the segment before it.
    pub fn new(repository_name: &str) -> Result<Self> {
        let mut analyzer = build_stemmed_code_analyzer();
        let (namespace, leaf) = repository_name
            .rsplit_once('/')
            .unwrap_or(("", repository_name));
        let leaf = terms(&mut analyzer, leaf);
        let organization = terms(
            &mut analyzer,
            namespace.rsplit('/').next().unwrap_or_default(),
        );
        let mut name: HashMap<String, u32> = HashMap::new();
        analyze(&mut analyzer, repository_name, |term| {
            add(&mut name, term, 1);
        });
        Ok(Self {
            analyzer,
            name: name.into_iter().collect(),
            fields: Default::default(),
            builder: ModuleIndexBuilder::new(repository_name, leaf, organization)?,
        })
    }

    /// Adds the next module; its path follows the last one's.
    pub fn add(&mut self, module: &ModuleMetadata) -> Result<()> {
        let Self {
            analyzer,
            name,
            fields,
            builder,
        } = self;
        for field in fields.iter_mut() {
            field.clear();
        }
        let surface = &mut fields[ModuleField::Surface.index()];
        for (term, count) in name.iter() {
            add(surface, term, *count);
        }
        for text in std::iter::once(module.identity.path.as_str())
            .chain(module.filenames.iter().map(String::as_str))
        {
            analyze(analyzer, text, |term| add(surface, term, 1));
        }
        let concepts = &mut fields[ModuleField::Concepts.index()];
        for concept in &module.concepts {
            analyze(analyzer, &concept.name, |term| add(concepts, term, 1));
        }
        concepts.values_mut().for_each(|f| *f = 1);
        let identifiers = &mut fields[ModuleField::Identifiers.index()];
        // An identifier counted zero times adds no terms.
        for (identifier, count) in module.identifiers.iter().filter(|(_, c)| *c > 0) {
            analyze(analyzer, identifier, |term| add(identifiers, term, *count));
        }
        let imports = &mut fields[ModuleField::Imports.index()];
        for import in module.imports.iter().chain(&module.import_terms) {
            analyze(analyzer, import, |term| add(imports, term, 1));
        }
        let category = match module.category.as_str() {
            "source" => ModuleCategory::Source,
            "tests" => ModuleCategory::Tests,
            _ => ModuleCategory::Other,
        };
        builder.push(
            &module.identity.path,
            module.quality_millis,
            category,
            std::array::from_fn(|f| fields[f].drain().collect()),
        )
    }

    /// The section's bytes.
    pub fn finish(self) -> Result<Vec<u8>> {
        self.builder.finish()
    }
}

/// The module index of a repository's modules, in any order.
pub fn encode_module_index(repository_name: &str, modules: &[ModuleMetadata]) -> Result<Vec<u8>> {
    let mut sorted: Vec<&ModuleMetadata> = modules.iter().collect();
    sorted.sort_by(|a, b| a.identity.path.cmp(&b.identity.path));
    let mut writer = ModuleIndexWriter::new(repository_name)?;
    for module in sorted {
        writer.add(module)?;
    }
    writer.finish()
}

fn add(field: &mut HashMap<String, u32>, term: &str, count: u32) {
    match field.get_mut(term) {
        Some(f) => *f = f.saturating_add(count),
        None => {
            field.insert(term.to_owned(), count);
        }
    }
}

/// The distinct analyzed terms of a repository name segment, as a module text's terms are
/// analyzed.
fn terms(analyzer: &mut TextAnalyzer, segment: &str) -> Vec<String> {
    let mut terms = vec![];
    analyze(analyzer, segment, |t| {
        if !terms.iter().any(|x: &String| x == t) {
            terms.push(t.to_owned());
        }
    });
    terms
}

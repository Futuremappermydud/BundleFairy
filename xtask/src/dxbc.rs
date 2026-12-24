//! Round-trips every `.dxbc` file in a directory and summarises what they use.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use bundle_fairy_shader::{
    dxbc::{self, Chunk, Reflection, Signature, SignatureLayout, SignatureSemantic},
    sm5::{Declaration, Instruction, Program, RegisterFile, Stage},
};

#[derive(Default)]
struct Summary {
    checksums: usize,
    containers: usize,
    programs: usize,
    signatures: usize,
    reflections: usize,
    /// Programs with each stage, declaration or feature.
    features: BTreeMap<String, usize>,
    /// Uses and programs for each opcode.
    opcodes: BTreeMap<&'static str, (usize, usize)>,
}

pub fn check(dir: &Path) -> Result<()> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("{}", dir.display()))? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "dxbc")
        {
            paths.push(path);
        }
    }
    paths.sort();
    ensure!(!paths.is_empty(), "no .dxbc files in {}", dir.display());

    let mut summary = Summary::default();
    let mut failed = 0;
    for path in &paths {
        if let Err(error) = check_file(&fs::read(path)?, &mut summary) {
            failed += 1;
            eprintln!("{}: {error:#}", path.display());
        }
    }
    summary.print();
    println!("{} of {} shaders ok", paths.len() - failed, paths.len());
    ensure!(failed == 0, "{failed} shaders failed");
    Ok(())
}

/// Every check runs even if an earlier one fails, so the totals are exact.
fn check_file(blob: &[u8], summary: &mut Summary) -> Result<()> {
    let checksum = dxbc::checksum(blob)? == dxbc::stored_checksum(blob)?;
    summary.checksums += usize::from(checksum);
    let mut problems = Vec::new();
    if !checksum {
        problems.push("wrong checksum".to_owned());
    }

    let mut rebuilt = Vec::new();
    for chunk in dxbc::chunks(blob)? {
        let tag = chunk.tag.escape_ascii();
        match check_chunk(chunk, summary) {
            Ok(data) => {
                if data != chunk.data {
                    problems.push(format!("{tag} changed"));
                }
                rebuilt.push((chunk.tag, data));
            }
            Err(error) => problems.push(format!("{tag}: {error:#}")),
        }
    }
    let chunks: Vec<Chunk> = rebuilt
        .iter()
        .map(|(tag, data)| Chunk { tag: *tag, data })
        .collect();
    if dxbc::build(&chunks)? == blob {
        summary.containers += 1;
    } else {
        problems.push("container changed".to_owned());
    }
    ensure!(problems.is_empty(), "{}", problems.join("; "));
    Ok(())
}

/// Decodes and re-encodes one chunk. Other chunks are returned as they are.
fn check_chunk(chunk: Chunk, summary: &mut Summary) -> Result<Vec<u8>> {
    let same = |data: &Vec<u8>| usize::from(data == chunk.data);
    if matches!(&chunk.tag, b"SHDR" | b"SHEX") {
        let program = Program::decode(chunk.data)?;
        ensure!(!program.to_string().is_empty(), "empty disassembly");
        let data = program.encode()?;
        summary.programs += same(&data);
        summary.count_program(&program);
        return Ok(data);
    }
    if SignatureLayout::from_tag(chunk.tag).is_some() {
        let signature = Signature::decode(chunk.tag, chunk.data)?;
        let data = signature.encode()?;
        summary.signatures += same(&data);
        let direction = if chunk.tag.starts_with(b"I") {
            "input"
        } else {
            "output"
        };
        let systems: BTreeSet<_> = signature
            .elements
            .iter()
            .map(|element| element.system)
            .filter(|system| *system != SignatureSemantic::None)
            .collect();
        for system in systems {
            summary.feature(format!("{direction} {system}"));
        }
        return Ok(data);
    }
    if &chunk.tag == b"RDEF" {
        Reflection::decode(chunk.data)?;
        summary.reflections += 1;
    }
    Ok(chunk.data.to_vec())
}

impl Summary {
    fn feature(&mut self, name: String) {
        *self.features.entry(name).or_default() += 1;
    }

    fn count_program(&mut self, program: &Program) {
        let Program {
            stage,
            major,
            minor,
            ..
        } = program;
        self.feature(format!("stage {stage}_{major}_{minor}"));
        let (mut found, mut opcodes) = (BTreeSet::new(), BTreeSet::new());
        for instruction in &program.instructions {
            match instruction {
                Instruction::Operation(operation) => {
                    let name = operation.opcode.name();
                    self.opcodes.entry(name).or_default().0 += 1;
                    opcodes.insert(name);
                }
                Instruction::ImmediateConstantBuffer(_) => {
                    found.insert("immediate constant buffer".to_owned());
                }
                Instruction::CustomData { class, .. } => {
                    found.insert(format!("custom data {class}"));
                }
                Instruction::Declaration(declaration) => match declaration {
                    Declaration::Resource { dimension, .. } => {
                        found.insert(format!("resource {dimension}"));
                    }
                    Declaration::ResourceRaw(_) => {
                        found.insert("resource raw_buffer".into());
                    }
                    Declaration::ResourceStructured { .. } => {
                        found.insert("resource structured_buffer".into());
                    }
                    Declaration::ConstantBuffer { dynamic: true, .. } => {
                        found.insert("dynamically indexed constant buffer".into());
                    }
                    Declaration::IndexableTemp { .. } => {
                        found.insert("indexable temp".into());
                    }
                    Declaration::Output { register, .. }
                        if *stage == Stage::Pixel
                            && register.register().map(|(file, _)| file)
                                != Some(RegisterFile::Output) =>
                    {
                        found.insert(format!("pixel output {register}"));
                    }
                    _ => {}
                },
            }
        }
        for name in opcodes {
            self.opcodes.entry(name).or_default().1 += 1;
        }
        for name in found {
            self.feature(name);
        }
    }

    fn print(&self) {
        println!("programs with each feature:");
        for (name, count) in &self.features {
            println!("  {count:6} {name}");
        }
        println!("{} distinct opcodes (uses, programs):", self.opcodes.len());
        let mut opcodes: Vec<_> = self.opcodes.iter().collect();
        opcodes.sort_by_key(|(_, counts)| std::cmp::Reverse(**counts));
        for (name, (uses, programs)) in opcodes {
            println!("  {uses:6} {programs:6} {name}");
        }
        println!(
            "exact: {} checksums, {} containers, {} programs, {} signatures; {} RDEF decoded",
            self.checksums, self.containers, self.programs, self.signatures, self.reflections
        );
    }
}

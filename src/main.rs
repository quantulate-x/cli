use std::{env, error::Error, fmt, fs, path::PathBuf, process};

use quosep_qci::{Circuit, Control, Gate, GateOperation, Operation};
#[cfg(feature = "cuda")]
use quosep_qcuda::CudaBackend;
use quosep_qopt::{
    ProofCatalog, QPROOF_CATALOG_REVISION,
    egraph::{
        SaturationLimits,
        qci::{CircuitCostModel, optimize_qci_circuit},
    },
    generate_candidates,
};
use quosep_qplanner::{BackendSelection, Planner};
use quosep_qreport::{
    Block, LatexConfig, Report, Section, execution_report, optimization_report, render,
    shrink_report,
};
use quosep_qshrink::{OracleOutcome, ShrinkConfig, ShrinkRequest, ShrinkResult, shrink};
use quosep_qsim::{
    BackendId, BackendRegistry, ExecutionMode, ExecutionRequest, ShotOutput, run_trajectory,
};

#[derive(Debug)]
struct CliError(String);

impl fmt::Display for CliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for CliError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    StateVector,
    Trajectory,
    Shots,
}

impl Mode {
    fn parse(value: &str) -> Result<Self, CliError> {
        match value {
            "statevector" => Ok(Self::StateVector),
            "trajectory" => Ok(Self::Trajectory),
            "shots" => Ok(Self::Shots),
            _ => Err(CliError(format!(
                "unknown mode '{value}'; expected statevector, trajectory, or shots"
            ))),
        }
    }

    fn request(self, shots: usize, seed: u64) -> ExecutionRequest {
        let mode = match self {
            Self::StateVector => ExecutionMode::StateVector,
            Self::Trajectory => ExecutionMode::Trajectory,
            Self::Shots => ExecutionMode::Shots {
                shots,
                output: ShotOutput::AggregatedCounts,
            },
        };
        ExecutionRequest::new(mode, seed)
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::StateVector => "statevector",
            Self::Trajectory => "trajectory",
            Self::Shots => "shots",
        }
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("quosep: {error}");
        process::exit(2);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let Some(command) = args.next() else {
        print_help();
        return Ok(());
    };

    if command == "--help" || command == "-h" {
        print_help();
        return Ok(());
    }
    if command == "--version" || command == "-V" {
        println!("quosep {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    let optimize_subcommand = if command == "optimize" {
        Some(args.next().ok_or_else(|| {
            CliError("optimize requires the 'propose' or 'apply' subcommand".into())
        })?)
    } else {
        None
    };
    if !["validate", "run", "optimize", "shrink", "export"].contains(&command.as_str()) {
        return Err(Box::new(CliError(format!("unknown command '{command}'"))));
    }
    if command == "optimize" && !matches!(optimize_subcommand.as_deref(), Some("propose" | "apply"))
    {
        return Err(Box::new(CliError(
            "expected 'quosep optimize propose' or 'quosep optimize apply'".into(),
        )));
    }

    let mut example: Option<String> = None;
    let mut input_path: Option<PathBuf> = None;
    let mut output_path: Option<PathBuf> = None;
    let mut format: Option<String> = None;
    let mut mode = Mode::Shots;
    let mut shots = 1_000_usize;
    let mut seed = 42_u64;
    let mut report_path: Option<PathBuf> = None;
    let mut backend_name: Option<String> = None;
    let mut candidate_fingerprints: Vec<[u8; 32]> = Vec::new();

    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--example" => {
                example = Some(
                    args.next()
                        .ok_or_else(|| CliError("--example requires a value".into()))?,
                );
            }
            "--input" => {
                input_path = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| CliError("--input requires a path".into()))?,
                ));
            }
            "--output" => {
                output_path =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        CliError("--output requires a path".into())
                    })?));
            }
            "--format" => {
                format = Some(
                    args.next()
                        .ok_or_else(|| CliError("--format requires a value".into()))?,
                );
            }
            "--mode" => {
                let value = args
                    .next()
                    .ok_or_else(|| CliError("--mode requires a value".into()))?;
                mode = Mode::parse(&value)?;
            }
            "--shots" => {
                let value = args
                    .next()
                    .ok_or_else(|| CliError("--shots requires a value".into()))?;
                shots = value
                    .parse()
                    .map_err(|_| CliError(format!("invalid shot count '{value}'")))?;
            }
            "--seed" => {
                let value = args
                    .next()
                    .ok_or_else(|| CliError("--seed requires a value".into()))?;
                seed = value
                    .parse()
                    .map_err(|_| CliError(format!("invalid seed '{value}'")))?;
            }
            "--backend" => {
                backend_name = Some(
                    args.next()
                        .ok_or_else(|| CliError("--backend requires a value".into()))?,
                );
            }
            "--report" => {
                report_path =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        CliError("--report requires a path".into())
                    })?));
            }
            "--candidate" => {
                let value = args.next().ok_or_else(|| {
                    CliError("--candidate requires a 64-character hexadecimal fingerprint".into())
                })?;
                candidate_fingerprints.push(parse_fingerprint(&value)?);
            }
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            unknown => return Err(Box::new(CliError(format!("unknown argument '{unknown}'")))),
        }
    }

    if !candidate_fingerprints.is_empty()
        && !(command == "optimize" && optimize_subcommand.as_deref() == Some("apply"))
    {
        return Err(Box::new(CliError(
            "--candidate is only valid with optimize apply".into(),
        )));
    }
    if backend_name.is_some() && command != "run" {
        return Err(Box::new(CliError(
            "--backend is only valid with the run command".into(),
        )));
    }
    if input_path.is_some()
        && !(matches!(command.as_str(), "validate" | "run")
            || (command == "optimize"
                && matches!(optimize_subcommand.as_deref(), Some("propose" | "apply"))))
    {
        return Err(Box::new(CliError(
            "--input is valid with validate, run, optimize propose, and optimize apply".into(),
        )));
    }
    if output_path.is_some()
        && !(command == "export"
            || (command == "optimize" && optimize_subcommand.as_deref() == Some("apply")))
    {
        return Err(Box::new(CliError(
            "--output is valid with export and optimize apply".into(),
        )));
    }
    if format.is_some() && command != "export" {
        return Err(Box::new(CliError(
            "--format is only valid with export".into(),
        )));
    }
    if report_path.is_some() && !matches!(command.as_str(), "run" | "shrink" | "optimize") {
        return Err(Box::new(CliError(
            "--report is not valid for this command".into(),
        )));
    }

    if command == "shrink" {
        if input_path.is_some() || example.as_deref() != Some("measured-one") {
            return Err(Box::new(CliError(
                "shrink currently requires --example measured-one".into(),
            )));
        }
        let original = measured_one_circuit();
        original.validate()?;
        let result = run_shrink_example(seed)?;
        println!(
            "shrink: {:?}, operations: {} -> {}, qubits: {} -> {}, oracle calls: {}",
            result.status,
            result.original_operation_count,
            result.final_operation_count,
            result.original_num_qubits,
            result.final_num_qubits,
            result.oracle_calls
        );
        let report_path =
            report_path.ok_or_else(|| CliError("shrink requires --report <path>".into()))?;
        let report = shrink_report(
            &original,
            &result,
            seed,
            "the first classical measurement bit is true",
        );
        let tex = render(&report, LatexConfig::default())?;
        fs::write(&report_path, tex)?;
        println!("report: {}", report_path.display());
        return Ok(());
    }

    if command == "optimize" {
        match optimize_subcommand.as_deref() {
            Some("propose") => {
                if example.is_some() && input_path.is_some() {
                    return Err(Box::new(CliError(
                        "choose either --example or --input for optimize propose".into(),
                    )));
                }
                let circuit = if let Some(path) = input_path.as_ref() {
                    let source = fs::read_to_string(path)?;
                    quosep_openqasm3_layer::from_openqasm(&source)?
                } else {
                    match example.as_deref() {
                        Some("redundant-x") => redundant_x_circuit(),
                        Some(other) => {
                            return Err(Box::new(CliError(format!(
                                "unknown optimization example '{other}'; currently available: redundant-x"
                            ))));
                        }
                        None => {
                            return Err(Box::new(CliError(
                                "provide either --example redundant-x or --input <circuit.qasm>"
                                    .into(),
                            )));
                        }
                    }
                };
                circuit.validate()?;
                let catalog = ProofCatalog::qproof_v1();
                let result = generate_candidates(&circuit, &catalog)?;
                println!("proof catalog: {}", result.proof_catalog_revision);
                println!("proposals: {}", result.candidates.len());
                for candidate in &result.candidates {
                    println!(
                        "{}: fingerprint={}, local={:?}, circuit-context={:?}, source={:?}",
                        candidate.rule_id.stable_name(),
                        fingerprint_hex(&candidate.fingerprint),
                        candidate.local_proof_status,
                        candidate.circuit_context_proof_status,
                        candidate.source_indices
                    );
                }
                let report_path = report_path
                    .ok_or_else(|| CliError("optimize propose requires --report <path>".into()))?;
                let report = optimization_report(&circuit, &result);
                let tex = render(&report, LatexConfig::default())?;
                fs::write(&report_path, tex)?;
                println!("report: {}", report_path.display());
                return Ok(());
            }
            Some("apply") => {
                if example.is_some() && input_path.is_some() {
                    return Err(Box::new(CliError(
                        "choose either --example or --input for optimize apply".into(),
                    )));
                }
                let (circuit, circuit_label) = if let Some(path) = input_path {
                    let source = fs::read_to_string(&path)?;
                    let circuit = quosep_openqasm3_layer::from_openqasm(&source)?;
                    let label = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("OpenQASM 3 input")
                        .to_owned();
                    (circuit, label)
                } else {
                    match example.as_deref() {
                        Some("redundant-x") => (redundant_x_circuit(), "redundant-x".to_owned()),
                        Some(other) => {
                            return Err(Box::new(CliError(format!(
                                "unknown optimization example '{other}'; currently available: redundant-x"
                            ))));
                        }
                        None => {
                            return Err(Box::new(CliError(
                                "provide either --example redundant-x or --input <circuit.qasm>"
                                    .into(),
                            )));
                        }
                    }
                };
                circuit.validate()?;
                let output_path = output_path
                    .ok_or_else(|| CliError("optimize apply requires --output <path>".into()))?;

                if candidate_fingerprints.is_empty() {
                    let result = optimize_qci_circuit(
                        &circuit,
                        SaturationLimits::default(),
                        CircuitCostModel::GateCount,
                    )?;
                    let source = quosep_openqasm3_layer::to_openqasm(&result.circuit)?;
                    fs::write(&output_path, source)?;
                    println!("proof catalog: {QPROOF_CATALOG_REVISION}");
                    println!("selection: automatic equality saturation");
                    println!("accepted rewrites: {}", result.accepted_rewrites);
                    println!(
                        "operations: {} -> {}",
                        circuit.operations.len(),
                        result.circuit.operations.len()
                    );
                    println!("cost model: gate-count (cost={})", result.cost);
                    println!(
                        "e-graph: {} equivalent circuits, {} e-nodes, {} e-classes",
                        result.equivalent_circuits,
                        result.saturation.e_nodes,
                        result.saturation.e_classes
                    );
                    println!(
                        "saturation: {:?} after {} iterations",
                        result.saturation.stop_reason, result.saturation.iterations
                    );
                    for rewrite in &result.applied_rewrites {
                        println!(
                            "applied: {} fingerprint={} source={:?} replacement_operations={}",
                            rewrite.rule_id,
                            fingerprint_hex(&rewrite.fingerprint),
                            rewrite.source_operation_indices,
                            rewrite.replacement_operation_count
                        );
                    }
                    if result.saturation.stop_reason
                        != quosep_qopt::egraph::SaturationStopReason::Saturated
                    {
                        eprintln!(
                            "warning: optimization stopped at a resource limit; the extracted circuit is the best representative found, not a global-optimality claim"
                        );
                    }
                    if let Some(report_path) = report_path {
                        let report = applied_optimization_report(
                            &circuit_label,
                            &circuit,
                            &result,
                            QPROOF_CATALOG_REVISION,
                        );
                        let tex = render(&report, LatexConfig::default())?;
                        fs::write(&report_path, tex)?;
                        println!("report: {}", report_path.display());
                    }
                } else {
                    let result =
                        quosep_qopt::apply_selected_candidates(&circuit, &candidate_fingerprints)?;
                    let source = quosep_openqasm3_layer::to_openqasm(&result.circuit)?;
                    fs::write(&output_path, source)?;
                    println!("proof catalog: {QPROOF_CATALOG_REVISION}");
                    println!(
                        "selection: explicit ({} candidate(s))",
                        result.applied_rewrites.len()
                    );
                    println!(
                        "operations: {} -> {}",
                        circuit.operations.len(),
                        result.circuit.operations.len()
                    );
                    for rewrite in &result.applied_rewrites {
                        println!(
                            "applied: {} fingerprint={} source={:?} replacement_operations={}",
                            rewrite.rule_id,
                            fingerprint_hex(&rewrite.fingerprint),
                            rewrite.source_operation_indices,
                            rewrite.replacement_operation_count
                        );
                    }
                    if let Some(report_path) = report_path {
                        let report = selected_optimization_report(
                            &circuit_label,
                            &circuit,
                            &result,
                            QPROOF_CATALOG_REVISION,
                        );
                        let tex = render(&report, LatexConfig::default())?;
                        fs::write(&report_path, tex)?;
                        println!("report: {}", report_path.display());
                    }
                }
                println!("output: {}", output_path.display());
                return Ok(());
            }
            _ => unreachable!("optimize subcommand was validated above"),
        }
    }

    if command == "export" {
        if input_path.is_some() || example.as_deref() != Some("bell") {
            return Err(Box::new(CliError(
                "export currently requires --example bell".into(),
            )));
        }
        if format.as_deref() != Some("openqasm3") {
            return Err(Box::new(CliError(
                "export requires --format openqasm3".into(),
            )));
        }
        let output_path =
            output_path.ok_or_else(|| CliError("export requires --output <path>".into()))?;
        let circuit = bell_circuit(Mode::Shots);
        let source = quosep_openqasm3_layer::to_openqasm(&circuit)?;
        fs::write(&output_path, source)?;
        println!(
            "exported QCI circuit as OpenQASM 3: {}",
            output_path.display()
        );
        return Ok(());
    }

    if example.is_some() && input_path.is_some() {
        return Err(Box::new(CliError(
            "choose either --example or --input, not both".into(),
        )));
    }
    if command == "validate" || command == "run" {
        if command == "run" && mode == Mode::Shots && shots == 0 {
            return Err(Box::new(CliError(
                "--shots must be greater than zero".into(),
            )));
        }
        let (circuit, circuit_label) = if let Some(path) = input_path {
            let source = fs::read_to_string(&path)?;
            let circuit = quosep_openqasm3_layer::from_openqasm(&source)?;
            let label = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("OpenQASM 3 input")
                .to_owned();
            (circuit, label)
        } else {
            match example.as_deref() {
                Some("bell") => (bell_circuit(mode), "bell".to_owned()),
                Some(other) => {
                    return Err(Box::new(CliError(format!(
                        "unknown example '{other}'; currently available: bell"
                    ))));
                }
                None => {
                    return Err(Box::new(CliError(
                        "provide either --example bell or --input <circuit.qasm>".into(),
                    )));
                }
            }
        };
        circuit.validate()?;

        if command == "validate" {
            println!(
                "QCI {} circuit valid: source={circuit_label}, qubits={}, classical_bits={}, operations={}",
                circuit.ir_version,
                circuit.num_qubits,
                circuit.num_clbits,
                circuit.operations.len()
            );
            return Ok(());
        }

        let request = mode.request(shots, seed);
        let mut registry = BackendRegistry::new();
        let selection = if let Some(name) = backend_name {
            let id = BackendId::new(name)?;
            if id.as_str() == "nvidia.cuda.statevector" {
                if !matches!(request.mode, ExecutionMode::StateVector) {
                    return Err(Box::new(CliError(
                        "nvidia.cuda.statevector supports only --mode statevector".into(),
                    )));
                }
                #[cfg(feature = "cuda")]
                registry.register(id.clone(), CudaBackend::new(0)?)?;
                #[cfg(not(feature = "cuda"))]
                return Err(Box::new(CliError(
                    "CUDA backend requested; rebuild quosep with --features cuda".into(),
                )));
            }
            BackendSelection::Explicit(id)
        } else {
            BackendSelection::Auto
        };
        let plan = Planner::new().plan_with_registry(&circuit, request, selection, &registry)?;
        let output = registry.execute_by_id(&plan.backend, &circuit, plan.request)?;

        println!("backend: {}", plan.backend.as_str());
        println!("selection: {:?} ({:?})", plan.selection, plan.reason);
        println!("mode: {}", mode.as_str());
        println!("result: {output:#?}");

        let report_path =
            report_path.ok_or_else(|| CliError("run requires --report <path>".into()))?;
        let report = execution_report(&circuit_label, seed, &circuit, &plan, &output);
        let tex = render(&report, LatexConfig::default())?;
        fs::write(&report_path, tex)?;
        println!("report: {}", report_path.display());
        return Ok(());
    }

    unreachable!("all supported commands are handled above")
}

fn measured_one_circuit() -> Circuit {
    let mut circuit = Circuit::new(2);
    circuit.num_clbits = 1;
    circuit
        .operations
        .push(Operation::Gate(GateOperation::new(Gate::X, vec![0])));
    circuit
        .operations
        .push(Operation::Gate(GateOperation::new(Gate::H, vec![1])));
    circuit.operations.push(Operation::Measure {
        qubit: 0,
        target: 0,
        op_id: Some("measure-q0".into()),
    });
    circuit
}

fn run_shrink_example(seed: u64) -> Result<ShrinkResult, Box<dyn Error>> {
    let circuit = measured_one_circuit();
    let mut oracle = |candidate: &Circuit| match run_trajectory(candidate, seed) {
        Ok(result) if result.classical_bits.first().copied() == Some(true) => OracleOutcome::Fail,
        Ok(_) => OracleOutcome::Pass,
        Err(error) => OracleOutcome::Inconclusive {
            reason: error.to_string(),
        },
    };
    let result = shrink(ShrinkRequest {
        circuit: &circuit,
        oracle: &mut oracle,
        config: ShrinkConfig::default(),
        cancellation: None,
    })?;
    Ok(result)
}

fn redundant_x_circuit() -> Circuit {
    let mut circuit = Circuit::new(1);
    circuit
        .operations
        .push(Operation::Gate(GateOperation::new(Gate::X, vec![0])));
    circuit
        .operations
        .push(Operation::Gate(GateOperation::new(Gate::X, vec![0])));
    circuit
}

fn parse_fingerprint(value: &str) -> Result<[u8; 32], CliError> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(CliError(format!(
            "invalid candidate fingerprint '{value}'; expected exactly 64 hexadecimal characters"
        )));
    }
    let mut fingerprint = [0_u8; 32];
    for (index, byte) in fingerprint.iter_mut().enumerate() {
        let offset = index * 2;
        *byte = u8::from_str_radix(&value[offset..offset + 2], 16)
            .map_err(|_| CliError(format!("invalid candidate fingerprint '{value}'")))?;
    }
    Ok(fingerprint)
}

fn fingerprint_hex(fingerprint: &[u8; 32]) -> String {
    fingerprint
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn selected_optimization_report(
    circuit_label: &str,
    original: &Circuit,
    result: &quosep_qopt::SelectedOptimizationResult,
    proof_catalog_revision: &str,
) -> Report {
    let rewrite_rows = result
        .applied_rewrites
        .iter()
        .map(|rewrite| {
            format!(
                "{}: source={:?}, fingerprint={}, replacement operations={}",
                rewrite.rule_id,
                rewrite.source_operation_indices,
                fingerprint_hex(&rewrite.fingerprint),
                rewrite.replacement_operation_count
            )
        })
        .collect::<Vec<_>>();
    let provenance_rows = result
        .operation_provenance
        .iter()
        .map(|origin| {
            format!(
                "output[{}] <- input {:?}; rule={}",
                origin.output_index,
                origin.source_operation_indices,
                origin.rule_id.as_deref().unwrap_or("unchanged")
            )
        })
        .collect::<Vec<_>>();
    Report {
        title: "Quosep selected optimization".into(),
        abstract_text: Some("Only explicitly selected candidates with verified local and circuit-context proofs were applied.".into()),
        sections: vec![
            Section::new("Input").with_block(Block::Paragraph(format!("Source: {circuit_label}. Operations: {}. Qubits: {}.", original.operations.len(), original.num_qubits))),
            Section::new("Selection").with_block(Block::BulletList(vec![
                format!("QProof catalog revision: {proof_catalog_revision}"),
                format!("Applied selected candidates: {}", result.applied_rewrites.len()),
                "Unselected candidates were not applied.".into(),
            ])),
            Section::new("Applied rewrite trace").with_block(Block::BulletList(rewrite_rows)),
            Section::new("Operation provenance").with_block(Block::BulletList(provenance_rows)),
            Section::new("Output").with_block(Block::Paragraph(format!("Operations: {}. Qubits: {}. The original QCI circuit was not mutated.", result.circuit.operations.len(), result.circuit.num_qubits))),
        ],
        ..Report::default()
    }
}

fn applied_optimization_report(
    circuit_label: &str,
    original: &Circuit,
    result: &quosep_qopt::egraph::qci::QciEGraphResult,
    proof_catalog_revision: &str,
) -> Report {
    let rewrite_rows = result
        .applied_rewrites
        .iter()
        .map(|rewrite| {
            format!(
                "{}: input operations {:?}, fingerprint {:02x?}, replacement operations {}",
                rewrite.rule_id,
                rewrite.source_operation_indices,
                rewrite.fingerprint,
                rewrite.replacement_operation_count
            )
        })
        .collect::<Vec<_>>();
    let provenance_rows = result
        .operation_provenance
        .iter()
        .map(|origin| {
            format!(
                "output[{}] <- input {:?}; rule={}",
                origin.output_index,
                origin.source_operation_indices,
                origin.rule_id.as_deref().unwrap_or("unchanged")
            )
        })
        .collect::<Vec<_>>();
    Report {
        title: "Quosep applied optimization".into(),
        abstract_text: Some(
            "Only transformations admitted by the pinned QProof catalog are included. Resource-limited saturation is not a global-optimality claim.".into(),
        ),
        sections: vec![
            Section::new("Input").with_block(Block::Paragraph(format!(
                "Source: {circuit_label}. Operations: {}. Qubits: {}.",
                original.operations.len(),
                original.num_qubits
            ))),
            Section::new("Optimization").with_block(Block::BulletList(vec![
                format!("QProof catalog revision: {proof_catalog_revision}"),
                format!("Accepted verified rewrites: {}", result.accepted_rewrites),
                "Cost model: gate-count".into(),
                format!("Extracted cost: {}", result.cost),
                format!(
                    "Equivalent circuit representatives: {}",
                    result.equivalent_circuits
                ),
                format!(
                    "Saturation: {:?} after {} iterations ({} e-nodes, {} e-classes)",
                    result.saturation.stop_reason,
                    result.saturation.iterations,
                    result.saturation.e_nodes,
                    result.saturation.e_classes
                ),
            ])),
            Section::new("Applied rewrite trace").with_block(Block::BulletList(rewrite_rows)),
            Section::new("Operation provenance").with_block(Block::BulletList(provenance_rows)),
            Section::new("Output").with_block(Block::Paragraph(format!(
                "Operations: {}. Qubits: {}. The original QCI circuit was not mutated.",
                result.circuit.operations.len(),
                result.circuit.num_qubits
            ))),
        ],
        ..Report::default()
    }
}

fn bell_circuit(mode: Mode) -> Circuit {
    let mut circuit = Circuit::new(2);

    circuit
        .operations
        .push(Operation::Gate(GateOperation::new(Gate::H, vec![0])));

    let mut controlled_x = GateOperation::new(Gate::X, vec![1]);
    controlled_x.controls.push(Control {
        qubit: 0,
        value: true,
    });
    circuit.operations.push(Operation::Gate(controlled_x));

    if mode != Mode::StateVector {
        circuit.num_clbits = 2;
        circuit.operations.push(Operation::Measure {
            qubit: 0,
            target: 0,
            op_id: Some("measure-q0".into()),
        });
        circuit.operations.push(Operation::Measure {
            qubit: 1,
            target: 1,
            op_id: Some("measure-q1".into()),
        });
    }

    circuit
}

fn print_help() {
    println!(
        "Quosep quosep

USAGE:
  quosep validate --example bell
  quosep run --example bell [--mode statevector|trajectory|shots]
      [--backend <id>] [--shots N] [--seed N] --report <path>
  quosep optimize propose --example redundant-x --report proposals.tex
  quosep optimize propose --input circuit.qasm --report proposals.tex
  quosep optimize apply --example redundant-x --output optimized.qasm [--report optimized.tex]
  quosep optimize apply --input circuit.qasm --output optimized.qasm [--report optimized.tex]
  quosep optimize apply --input circuit.qasm --candidate <fingerprint> [--candidate <fingerprint> ...] --output selected.qasm
  quosep shrink --example measured-one --seed 42 --report shrink.tex

EXAMPLES:
  quosep validate --example bell
  quosep run --example bell --mode shots --shots 1000 --seed 42 --report bell.tex
  quosep run --example bell --mode statevector --report bell-state.tex
  quosep run --example bell --mode statevector --backend cpu.statevector --report explicit.tex
  quosep optimize propose --example redundant-x --report proposals.tex
  quosep shrink --example measured-one --seed 42 --report shrink.tex

The CLI ships a built-in Bell circuit, a redundant-X optimization fixture,
and a measurement-predicate shrinking fixture. External circuit input uses the
QCI-compatible OpenQASM 3 subset."
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use quosep_qshrink::CompletionStatus;
    use quosep_qsim::ExecutionOutput;

    #[test]
    fn qshrink_preserves_the_measurement_predicate_and_removes_unrelated_work() {
        let result = run_shrink_example(42).expect("the deterministic oracle should complete");

        assert_eq!(result.status, CompletionStatus::OneMinimal);
        assert_eq!(result.original_operation_count, 3);
        assert_eq!(result.final_operation_count, 2);
        assert_eq!(result.original_num_qubits, 2);
        assert_eq!(result.final_num_qubits, 1);
        assert!(matches!(
            result.circuit.operations.as_slice(),
            [Operation::Gate(gate), Operation::Measure { .. }] if gate.gate == Gate::X
        ));
    }

    #[test]
    fn qshrink_report_contains_original_and_reduced_circuits() {
        let original = measured_one_circuit();
        let result = run_shrink_example(42).expect("the deterministic oracle should complete");
        let report = shrink_report(
            &original,
            &result,
            42,
            "the first classical measurement bit is true",
        );
        let tex = render(&report, LatexConfig::default()).expect("report should render");

        assert!(tex.contains("Predicate: the first classical measurement bit is true"));
        assert!(tex.contains("Reduction summary"));
        assert!(tex.contains(r"\usepackage{quantikz}"));
        assert!(tex.matches(r"\begin{quantikz}").count() >= 2);
    }

    #[test]
    fn candidate_fingerprint_parser_accepts_exact_32_byte_hex_values() {
        let value = "0123456789abcdef".repeat(4);
        let parsed = parse_fingerprint(&value).expect("valid fingerprint should parse");
        assert_eq!(fingerprint_hex(&parsed), value);
        assert!(parse_fingerprint("abcd").is_err());
        assert!(parse_fingerprint(&"z".repeat(64)).is_err());
    }

    #[test]
    fn optimize_apply_uses_verified_egraph_rewrites_without_mutating_input() {
        let circuit = redundant_x_circuit();
        let original = circuit.clone();
        let result = optimize_qci_circuit(
            &circuit,
            SaturationLimits::default(),
            CircuitCostModel::GateCount,
        )
        .expect("the built-in verified rewrite should optimize");
        assert_eq!(circuit, original);
        assert_eq!(result.accepted_rewrites, 1);
        assert_eq!(
            result.circuit.operations,
            vec![Operation::Gate(GateOperation::new(Gate::I, vec![0]))]
        );
        assert!(result.cost < original.operations.len() as f64);
        assert_eq!(
            result.saturation.stop_reason,
            quosep_qopt::egraph::SaturationStopReason::Saturated
        );
    }

    #[test]
    fn optimize_apply_output_round_trips_through_openqasm3() {
        let circuit = redundant_x_circuit();
        let result = optimize_qci_circuit(
            &circuit,
            SaturationLimits::default(),
            CircuitCostModel::GateCount,
        )
        .expect("optimization should complete");
        let source = quosep_openqasm3_layer::to_openqasm(&result.circuit)
            .expect("optimized circuit should export");
        let imported = quosep_openqasm3_layer::from_openqasm(&source)
            .expect("optimized OpenQASM should import");
        assert_eq!(imported, result.circuit);
    }

    #[test]
    fn optimize_apply_accepts_openqasm3_input() {
        let source = r#"OPENQASM 3.0;
include "stdgates.inc";
qubit[1] q;
x q[0];
x q[0];
"#;
        let circuit = quosep_openqasm3_layer::from_openqasm(source)
            .expect("the supported OpenQASM 3 input should import");
        let result = optimize_qci_circuit(
            &circuit,
            SaturationLimits::default(),
            CircuitCostModel::GateCount,
        )
        .expect("the imported circuit should optimize");
        assert_eq!(result.accepted_rewrites, 1);
        assert_eq!(
            result.circuit.operations,
            vec![Operation::Gate(GateOperation::new(Gate::I, vec![0]))]
        );
    }

    #[test]
    fn applied_optimization_report_records_proof_and_saturation_metadata() {
        let circuit = redundant_x_circuit();
        let result = optimize_qci_circuit(
            &circuit,
            SaturationLimits::default(),
            CircuitCostModel::GateCount,
        )
        .expect("optimization should complete");
        let report =
            applied_optimization_report("redundant-x", &circuit, &result, QPROOF_CATALOG_REVISION);
        let tex = render(&report, LatexConfig::default()).expect("report should render");
        assert!(tex.contains("Accepted verified rewrites: 1"));
        assert!(tex.contains(QPROOF_CATALOG_REVISION));
        assert!(tex.contains("Saturated"));
        assert!(tex.contains("original QCI circuit was not mutated"));
    }

    #[test]
    fn built_in_bell_circuit_is_valid_for_each_mode() {
        for mode in [Mode::StateVector, Mode::Trajectory, Mode::Shots] {
            let circuit = bell_circuit(mode);
            assert!(circuit.validate().is_ok());
            assert_eq!(circuit.num_qubits, 2);
            assert_eq!(
                circuit.num_clbits,
                if mode == Mode::StateVector { 0 } else { 2 }
            );
        }
    }

    #[test]
    fn qplanner_and_qsim_execute_aggregated_stabilizer_shots() {
        let circuit = bell_circuit(Mode::Shots);
        let request = Mode::Shots.request(64, 7);
        let plan = Planner::new()
            .plan(&circuit, request, BackendSelection::Auto)
            .expect("Bell shots should have a compatible backend");

        assert_eq!(plan.backend.as_str(), "cpu.stabilizer");
        let output = BackendRegistry::new()
            .execute_by_id(&plan.backend, &circuit, plan.request)
            .expect("planned backend should execute the request");
        assert!(matches!(output, ExecutionOutput::ShotCounts(_)));
    }

    #[test]
    fn statevector_workflow_uses_the_dense_reference_backend() {
        let circuit = bell_circuit(Mode::StateVector);
        let request = Mode::StateVector.request(1_000, 0);
        let plan = Planner::new()
            .plan(&circuit, request, BackendSelection::Auto)
            .expect("unitary Bell circuit should have a compatible backend");

        assert_eq!(plan.backend.as_str(), "cpu.statevector");
        let output = BackendRegistry::new()
            .execute_by_id(&plan.backend, &circuit, plan.request)
            .expect("planned backend should execute the request");
        match output {
            ExecutionOutput::StateVector(state) => assert_eq!(state.len(), 4),
            other => panic!("expected state vector, got {other:?}"),
        }
    }

    #[test]
    fn generated_report_contains_circuit_and_default_latex_packages() {
        let circuit = bell_circuit(Mode::Shots);
        let request = Mode::Shots.request(16, 42);
        let plan = Planner::new()
            .plan(&circuit, request, BackendSelection::Auto)
            .expect("Bell shots should have a compatible backend");
        let output = BackendRegistry::new()
            .execute_by_id(&plan.backend, &circuit, plan.request)
            .expect("planned backend should execute the request");

        let report = execution_report("bell", 42, &circuit, &plan, &output);
        let tex = render(&report, LatexConfig::default()).expect("report should render");

        assert!(tex.contains(r"\usepackage{quantikz}"));
        assert!(tex.contains(r"\usepackage{physics}"));
        assert!(tex.contains(r"\begin{quantikz}"));
        assert!(tex.contains(r"\ctrl{1}"));
        assert!(tex.contains(r"\targ{}"));
    }
}

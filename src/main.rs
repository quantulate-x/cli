use std::{env, error::Error, fmt, fs, path::PathBuf, process};

use quantulate_x_qci::{Circuit, Control, Gate, GateOperation, Operation};
#[cfg(feature = "cuda")]
use quantulate_x_qcuda::CudaBackend;
use quantulate_x_qopt::{OptimizationResult, ProofCatalog, generate_candidates};
use quantulate_x_qplanner::{BackendSelection, Planner};
use quantulate_x_qreport::{
    Block, CircuitCell, CircuitDiagram, LatexConfig, Report, Section, Table, render,
};
use quantulate_x_qshrink::{OracleOutcome, ShrinkConfig, ShrinkRequest, ShrinkResult, shrink};
use quantulate_x_qsim::{
    BackendId, BackendRegistry, ExecutionMode, ExecutionOutput, ExecutionRequest, ShotOutput,
    run_trajectory,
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
        eprintln!("q9x: {error}");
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
        println!("q9x {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    let optimize_subcommand = if command == "optimize" {
        Some(
            args.next()
                .ok_or_else(|| CliError("optimize requires the 'propose' subcommand".into()))?,
        )
    } else {
        None
    };
    if command != "validate" && command != "run" && command != "optimize" && command != "shrink" {
        return Err(Box::new(CliError(format!("unknown command '{command}'"))));
    }
    if command == "optimize" && optimize_subcommand.as_deref() != Some("propose") {
        return Err(Box::new(CliError("expected 'q9x optimize propose'".into())));
    }

    let mut example = None;
    let mut mode = Mode::Shots;
    let mut shots = 1_000_usize;
    let mut seed = 42_u64;
    let mut report_path: Option<PathBuf> = None;
    let mut backend_name: Option<String> = None;

    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--example" => example = args.next(),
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
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            unknown => return Err(Box::new(CliError(format!("unknown argument '{unknown}'")))),
        }
    }

    let example = example
        .ok_or_else(|| CliError("provide --example bell or --example redundant-x".into()))?;

    if command == "shrink" {
        if example != "measured-one" {
            return Err(Box::new(CliError(format!(
                "unknown shrink example '{example}'; currently available: measured-one"
            ))));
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
        let report = build_shrink_report(&original, &result, seed);
        let tex = render(&report, LatexConfig::default())?;
        fs::write(&report_path, tex)?;
        println!("report: {}", report_path.display());
        return Ok(());
    }

    if command == "optimize" {
        if example != "redundant-x" {
            return Err(Box::new(CliError(format!(
                "unknown optimization example '{example}'; currently available: redundant-x"
            ))));
        }
        let circuit = redundant_x_circuit();
        circuit.validate()?;
        let catalog = ProofCatalog::qproof_v1();
        let result = generate_candidates(&circuit, &catalog)?;
        println!("proof catalog: {}", result.proof_catalog_revision);
        println!("proposals: {}", result.candidates.len());
        for candidate in &result.candidates {
            println!(
                "{}: local={:?}, circuit-context={:?}, source={:?}",
                candidate.rule_id.stable_name(),
                candidate.local_proof_status,
                candidate.circuit_context_proof_status,
                candidate.source_indices
            );
        }
        let report_path = report_path
            .ok_or_else(|| CliError("optimize propose requires --report <path>".into()))?;
        let report = build_optimization_report(&circuit, &result);
        let tex = render(&report, LatexConfig::default())?;
        fs::write(&report_path, tex)?;
        println!("report: {}", report_path.display());
        return Ok(());
    }

    if example != "bell" {
        return Err(Box::new(CliError(format!(
            "unknown example '{example}'; currently available: bell"
        ))));
    }
    if command == "run" && mode == Mode::Shots && shots == 0 {
        return Err(Box::new(CliError(
            "--shots must be greater than zero".into(),
        )));
    }

    let circuit = bell_circuit(mode);
    circuit.validate()?;

    if command == "validate" {
        println!(
            "QCI {} circuit valid: example={example}, qubits={}, operations={}",
            circuit.ir_version,
            circuit.num_qubits,
            circuit.operations.len()
        );
        return Ok(());
    }

    if backend_name.is_some() && command != "run" {
        return Err(Box::new(CliError(
            "--backend is only valid with the run command".into(),
        )));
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
                "CUDA backend requested; rebuild q9x with --features cuda".into(),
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

    let report_path = report_path
        .ok_or_else(|| CliError("run requires --report <path> to write the LaTeX report".into()))?;
    let report = build_report(&example, mode, seed, &circuit, &plan, &output);
    let tex = render(&report, LatexConfig::default())?;
    fs::write(&report_path, tex)?;
    println!("report: {}", report_path.display());

    Ok(())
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

fn build_shrink_report(original: &Circuit, result: &ShrinkResult, seed: u64) -> Report {
    let trace_rows = result
        .trace
        .iter()
        .map(|entry| {
            vec![
                format!("{:?}", entry.reduction),
                format!("{:?}", entry.outcome),
                entry.accepted.to_string(),
            ]
        })
        .collect();
    let trace = Table::new(
        vec![
            "Reduction".into(),
            "Oracle outcome".into(),
            "Accepted".into(),
        ],
        trace_rows,
    );
    let summary = Table::new(
        vec!["Metric".into(), "Value".into()],
        vec![
            vec!["Status".into(), format!("{:?}", result.status)],
            vec![
                "Termination".into(),
                format!("{:?}", result.termination_reason),
            ],
            vec![
                "Operations".into(),
                format!(
                    "{} -> {}",
                    result.original_operation_count, result.final_operation_count
                ),
            ],
            vec![
                "Qubits".into(),
                format!(
                    "{} -> {}",
                    result.original_num_qubits, result.final_num_qubits
                ),
            ],
            vec!["Oracle calls".into(), result.oracle_calls.to_string()],
            vec![
                "Accepted candidates".into(),
                result.accepted_candidates.to_string(),
            ],
        ],
    );
    Report {
        title: "Quantulate-X circuit shrink report".into(),
        authors: vec!["Quantulate-X".into()],
        abstract_text: Some(
            "QShrink reduced a built-in circuit while preserving a caller-defined QSim trajectory predicate.".into(),
        ),
        sections: vec![
            Section::new("Oracle contract").with_block(Block::Paragraph(format!(
                "Predicate: the first classical measurement bit is true. QSim trajectory seed: {seed}. Oracle FAIL means the predicate remains true; PASS means it no longer holds. This is a demonstration predicate, not a claim that a simulator defect was discovered."
            ))),
            Section::new("Original circuit").with_block(Block::Circuit(circuit_diagram(original))),
            Section::new("Reduced circuit").with_block(Block::Circuit(circuit_diagram(&result.circuit))),
            Section::new("Reduction summary").with_block(Block::Table(summary)),
            Section::new("Reduction trace").with_block(Block::Table(trace)),
        ],
        ..Report::default()
    }
}

fn redundant_x_circuit() -> Circuit {
    let mut circuit = Circuit::new(1);
    let mut first = GateOperation::new(Gate::X, vec![0]);
    first.op_id = Some("x-first".into());
    let mut second = GateOperation::new(Gate::X, vec![0]);
    second.op_id = Some("x-second".into());
    circuit.operations.push(Operation::Gate(first));
    circuit.operations.push(Operation::Gate(second));
    circuit
}

fn build_optimization_report(circuit: &Circuit, result: &OptimizationResult) -> Report {
    let rows = result
        .candidates
        .iter()
        .map(|candidate| {
            let fingerprint = candidate
                .fingerprint
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            vec![
                candidate.rule_id.stable_name().into(),
                format!("{:?}", candidate.local_proof_status),
                format!("{:?}", candidate.circuit_context_proof_status),
                format!("{:?}", candidate.source_indices),
                candidate.theorem_ref.into(),
                fingerprint,
            ]
        })
        .collect();
    let candidates = Table::new(
        vec![
            "Rule".into(),
            "Local proof".into(),
            "Circuit proof".into(),
            "Source indices".into(),
            "Theorem".into(),
            "Fingerprint".into(),
        ],
        rows,
    );
    Report {
        title: "Quantulate-X optimization proposals".into(),
        authors: vec!["Quantulate-X".into()],
        abstract_text: Some(
            "QOpt generated proof-aware rewrite proposals using the pinned QProof catalog. Proposals are not applied to the input circuit.".into(),
        ),
        sections: vec![
            Section::new("Proof catalog").with_block(Block::Paragraph(format!(
                "Catalog revision: {}. The catalog metadata is backed by the QProof source revision pinned by QOpt.",
                result.proof_catalog_revision
            ))),
            Section::new("Input circuit").with_block(Block::Circuit(circuit_diagram(circuit))),
            Section::new("Rewrite proposals").with_block(Block::Table(candidates)),
            Section::new("Application status").with_block(Block::Paragraph(
                "QOpt v1 is proposal-only. No candidate was applied and the input QCI circuit remains unchanged.".into(),
            )),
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

fn build_report(
    example: &str,
    mode: Mode,
    seed: u64,
    circuit: &Circuit,
    plan: &quantulate_x_qplanner::ExecutionPlan,
    output: &ExecutionOutput,
) -> Report {
    let metadata = Table::new(
        vec!["Field".into(), "Value".into()],
        vec![
            vec!["Example".into(), example.into()],
            vec!["QCI version".into(), circuit.ir_version.clone()],
            vec!["Backend".into(), plan.backend.as_str().into()],
            vec!["Selection".into(), format!("{:?}", plan.reason)],
            vec!["Execution mode".into(), mode.as_str().into()],
            vec!["Seed".into(), seed.to_string()],
            vec!["Operations".into(), circuit.operations.len().to_string()],
        ],
    );

    let result_text = format!("{output:#?}");
    Report {
        title: format!("Quantulate-X execution report: {example}"),
        authors: vec!["Quantulate-X".into()],
        abstract_text: Some(
            "Generated by q9x from a validated QCI circuit, an explainable QPlanner execution plan, and a QSim result."
                .into(),
        ),
        sections: vec![
            Section::new("Execution metadata").with_block(Block::Table(metadata)),
            Section::new("Circuit").with_block(Block::Circuit(circuit_diagram(circuit))),
            Section::new("Execution result").with_block(Block::Paragraph(result_text)),
        ],
        ..Report::default()
    }
}

fn circuit_diagram(circuit: &Circuit) -> CircuitDiagram {
    let mut columns = Vec::with_capacity(circuit.operations.len());

    for operation in &circuit.operations {
        let mut column = vec![CircuitCell::Wire; circuit.num_qubits as usize];
        match operation {
            Operation::Gate(gate) if gate.targets.len() == 2 => {
                let first = gate.targets[0] as usize;
                let second = gate.targets[1] as usize;
                match gate.gate {
                    Gate::Cz => {
                        column[first] = CircuitCell::ControlZ {
                            offset: second as isize - first as isize,
                        };
                        column[second] = CircuitCell::ControlZTarget;
                    }
                    Gate::Swap => {
                        column[first] = CircuitCell::Swap {
                            offset: second as isize - first as isize,
                        };
                        column[second] = CircuitCell::SwapTarget;
                    }
                    _ => {
                        column[first] = CircuitCell::Gate(format!("{:?}", gate.gate));
                        column[second] = CircuitCell::Gate(format!("{:?}", gate.gate));
                    }
                }
            }
            Operation::Gate(gate) if !gate.targets.is_empty() => {
                let target = gate.targets[0] as usize;
                for control in &gate.controls {
                    let control_index = control.qubit as usize;
                    column[control_index] = CircuitCell::Control {
                        offset: target as isize - control_index as isize,
                    };
                }
                column[target] = if !gate.controls.is_empty() && gate.gate == Gate::X {
                    CircuitCell::Target
                } else {
                    CircuitCell::Gate(format!("{:?}", gate.gate))
                };
            }
            Operation::Measure { qubit, .. } => {
                column[*qubit as usize] = CircuitCell::Measure;
            }
            Operation::Reset { qubit, .. } => {
                column[*qubit as usize] = CircuitCell::Gate("Reset".into());
            }
            Operation::Barrier { qubits, .. } => {
                if qubits.is_empty() {
                    column.fill(CircuitCell::Barrier);
                } else {
                    for qubit in qubits {
                        column[*qubit as usize] = CircuitCell::Barrier;
                    }
                }
            }
            Operation::Gate(_) => {}
        }
        columns.push(column);
    }

    CircuitDiagram::new(
        (0..circuit.num_qubits)
            .map(|index| format!("q_{index}"))
            .collect(),
        columns,
    )
}

fn print_help() {
    println!(
        "Quantulate-X q9x

USAGE:
  q9x validate --example bell
  q9x run --example bell [--mode statevector|trajectory|shots]
      [--backend <id>] [--shots N] [--seed N] --report <path>
  q9x optimize propose --example redundant-x --report proposals.tex
  q9x shrink --example measured-one --seed 42 --report shrink.tex

EXAMPLES:
  q9x validate --example bell
  q9x run --example bell --mode shots --shots 1000 --seed 42 --report bell.tex
  q9x run --example bell --mode statevector --report bell-state.tex
  q9x run --example bell --mode statevector --backend cpu.statevector --report explicit.tex
  q9x optimize propose --example redundant-x --report proposals.tex
  q9x shrink --example measured-one --seed 42 --report shrink.tex

The initial CLI ships a built-in Bell circuit, a redundant-X optimization fixture,
and a measurement-predicate shrinking fixture.
Arbitrary circuit file input is intentionally deferred until a versioned non-JSON
interchange contract is specified."
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantulate_x_qshrink::CompletionStatus;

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
        let report = build_shrink_report(&original, &result, 42);
        let tex = render(&report, LatexConfig::default()).expect("report should render");

        assert!(tex.contains("Predicate: the first classical measurement bit is true"));
        assert!(tex.contains("Reduction summary"));
        assert!(tex.contains(r"\usepackage{quantikz}"));
        assert!(tex.matches(r"\begin{quantikz}").count() >= 2);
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

        let report = build_report("bell", Mode::Shots, 42, &circuit, &plan, &output);
        let tex = render(&report, LatexConfig::default()).expect("report should render");

        assert!(tex.contains(r"\usepackage{quantikz}"));
        assert!(tex.contains(r"\usepackage{physics}"));
        assert!(tex.contains(r"\begin{quantikz}"));
        assert!(tex.contains(r"\ctrl{1}"));
        assert!(tex.contains(r"\targ{}"));
    }
}

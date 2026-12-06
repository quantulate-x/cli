use std::{env, error::Error, fmt, fs, path::PathBuf, process};

use quosep_qci::{Circuit, Control, Gate, GateOperation, Operation};
#[cfg(feature = "cuda")]
use quosep_qcuda::CudaBackend;
use quosep_qopt::{ProofCatalog, generate_candidates};
use quosep_qplanner::{BackendSelection, Planner};
use quosep_qreport::{LatexConfig, execution_report, optimization_report, render, shrink_report};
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
        Some(
            args.next()
                .ok_or_else(|| CliError("optimize requires the 'propose' subcommand".into()))?,
        )
    } else {
        None
    };
    if !["validate", "run", "optimize", "shrink", "export"].contains(&command.as_str()) {
        return Err(Box::new(CliError(format!("unknown command '{command}'"))));
    }
    if command == "optimize" && optimize_subcommand.as_deref() != Some("propose") {
        return Err(Box::new(CliError(
            "expected 'quosep optimize propose'".into(),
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
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            unknown => return Err(Box::new(CliError(format!("unknown argument '{unknown}'")))),
        }
    }

    if backend_name.is_some() && command != "run" {
        return Err(Box::new(CliError(
            "--backend is only valid with the run command".into(),
        )));
    }
    if input_path.is_some() && !matches!(command.as_str(), "validate" | "run") {
        return Err(Box::new(CliError(
            "--input is only valid with validate and run".into(),
        )));
    }
    if output_path.is_some() && command != "export" {
        return Err(Box::new(CliError(
            "--output is only valid with export".into(),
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
        if input_path.is_some() || example.as_deref() != Some("redundant-x") {
            return Err(Box::new(CliError(
                "optimize propose currently requires --example redundant-x".into(),
            )));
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
        let report = optimization_report(&circuit, &result);
        let tex = render(&report, LatexConfig::default())?;
        fs::write(&report_path, tex)?;
        println!("report: {}", report_path.display());
        return Ok(());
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
    let mut first = GateOperation::new(Gate::X, vec![0]);
    first.op_id = Some("x-first".into());
    let mut second = GateOperation::new(Gate::X, vec![0]);
    second.op_id = Some("x-second".into());
    circuit.operations.push(Operation::Gate(first));
    circuit.operations.push(Operation::Gate(second));
    circuit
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
  quosep shrink --example measured-one --seed 42 --report shrink.tex

EXAMPLES:
  quosep validate --example bell
  quosep run --example bell --mode shots --shots 1000 --seed 42 --report bell.tex
  quosep run --example bell --mode statevector --report bell-state.tex
  quosep run --example bell --mode statevector --backend cpu.statevector --report explicit.tex
  quosep optimize propose --example redundant-x --report proposals.tex
  quosep shrink --example measured-one --seed 42 --report shrink.tex

The initial CLI ships a built-in Bell circuit, a redundant-X optimization fixture,
and a measurement-predicate shrinking fixture.
Arbitrary circuit file input is intentionally deferred until a versioned non-JSON
interchange contract is specified."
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

use std::{fs, process::Command};

#[test]
fn validate_command_checks_the_builtin_bell_circuit() {
    let output = Command::new(env!("CARGO_BIN_EXE_quosep"))
        .args(["validate", "--example", "bell"])
        .output()
        .expect("quosep binary should start");

    assert!(
        output.status.success(),
        "quosep failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("QCI 1.0 circuit valid"));
}

#[test]
fn run_command_executes_and_writes_a_latex_report() {
    let report_path =
        std::env::temp_dir().join(format!("quosep-report-{}.tex", std::process::id()));
    let output = Command::new(env!("CARGO_BIN_EXE_quosep"))
        .args([
            "run",
            "--example",
            "bell",
            "--mode",
            "shots",
            "--shots",
            "32",
            "--seed",
            "42",
            "--report",
        ])
        .arg(&report_path)
        .output()
        .expect("quosep binary should start");

    assert!(
        output.status.success(),
        "quosep failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("backend: cpu.stabilizer"));
    assert!(stdout.contains("report:"));

    let tex = fs::read_to_string(&report_path).expect("quosep should write the report");
    assert!(tex.contains(r"\usepackage{quantikz}"));
    assert!(tex.contains(r"\usepackage{physics}"));
    assert!(tex.contains(r"\begin{quantikz}"));
    fs::remove_file(report_path).expect("temporary report should be removable");
}

#[test]
fn optimize_propose_command_writes_qproof_backed_proposals() {
    let report_path = std::env::temp_dir().join(format!("quosep-opt-{}.tex", std::process::id()));
    let output = Command::new(env!("CARGO_BIN_EXE_quosep"))
        .args([
            "optimize",
            "propose",
            "--example",
            "redundant-x",
            "--report",
        ])
        .arg(&report_path)
        .output()
        .expect("quosep binary should start");

    assert!(
        output.status.success(),
        "quosep failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("proposals: 1"));
    assert!(stdout.contains("pauli.x.involution"));
    assert!(stdout.contains("local=Verified"));
    assert!(stdout.contains("circuit-context=Verified"));

    let tex = fs::read_to_string(&report_path).expect("quosep should write the proposal report");
    assert!(tex.contains("QProof"));
    assert!(tex.contains("pauli.x.involution"));
    assert!(tex.contains(r"Quosep.QProof.pauliXRule\_sound"));
    assert!(tex.contains("proposal-only"));
    fs::remove_file(report_path).expect("temporary report should be removable");
}

#[test]
fn shrink_command_preserves_the_predicate_and_writes_a_report() {
    let report_path =
        std::env::temp_dir().join(format!("quosep-shrink-{}.tex", std::process::id()));
    let output = Command::new(env!("CARGO_BIN_EXE_quosep"))
        .args([
            "shrink",
            "--example",
            "measured-one",
            "--seed",
            "42",
            "--report",
        ])
        .arg(&report_path)
        .output()
        .expect("quosep binary should start");

    assert!(
        output.status.success(),
        "quosep failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("shrink: OneMinimal"));
    assert!(stdout.contains("operations: 3 -> 2"));
    assert!(stdout.contains("qubits: 2 -> 1"));

    let tex = fs::read_to_string(&report_path).expect("quosep should write the shrink report");
    assert!(tex.contains("caller-defined failure predicate"));
    assert!(tex.contains("Reduction trace"));
    assert!(tex.contains(r"\usepackage{quantikz}"));
    fs::remove_file(report_path).expect("temporary report should be removable");
}

#[test]
fn run_command_honors_explicit_builtin_backend_selection() {
    let report_path =
        std::env::temp_dir().join(format!("quosep-explicit-{}.tex", std::process::id()));
    let output = Command::new(env!("CARGO_BIN_EXE_quosep"))
        .args([
            "run",
            "--example",
            "bell",
            "--mode",
            "statevector",
            "--backend",
            "cpu.statevector",
            "--report",
        ])
        .arg(&report_path)
        .output()
        .expect("quosep binary should start");

    assert!(
        output.status.success(),
        "quosep failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("backend: cpu.statevector"));
    fs::remove_file(report_path).expect("temporary report should be removable");
}

#[test]
fn validate_command_imports_a_qci_compatible_openqasm_file() {
    let input_path =
        std::env::temp_dir().join(format!("quosep-input-{}.qasm", std::process::id()));
    fs::write(
        &input_path,
        r#"OPENQASM 3.0;
include "stdgates.inc";
qubit[2] q;
bit[2] c;
h q[0];
ctrl @ x q[0], q[1];
c[0] = measure q[0];
c[1] = measure q[1];
"#,
    )
    .expect("OpenQASM fixture should be writable");

    let output = Command::new(env!("CARGO_BIN_EXE_quosep"))
        .args(["validate", "--input"])
        .arg(&input_path)
        .output()
        .expect("quosep binary should start");

    assert!(
        output.status.success(),
        "quosep failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("QCI 1.0 circuit valid"));
    assert!(stdout.contains("qubits=2"));
    assert!(stdout.contains("classical_bits=2"));
    fs::remove_file(input_path).expect("temporary OpenQASM input should be removable");
}

#[test]
fn run_command_executes_an_imported_openqasm_circuit_and_writes_a_report() {
    let input_path = std::env::temp_dir().join(format!("quosep-run-{}.qasm", std::process::id()));
    let report_path = std::env::temp_dir().join(format!("quosep-run-{}.tex", std::process::id()));
    fs::write(
        &input_path,
        r#"OPENQASM 3.0;
include "stdgates.inc";
qubit[2] q;
bit[2] c;
h q[0];
cx q[0], q[1];
c[0] = measure q[0];
c[1] = measure q[1];
"#,
    )
    .expect("OpenQASM fixture should be writable");

    let output = Command::new(env!("CARGO_BIN_EXE_quosep"))
        .args(["run", "--input"])
        .arg(&input_path)
        .args([
            "--mode", "shots", "--shots", "32", "--seed", "42", "--report",
        ])
        .arg(&report_path)
        .output()
        .expect("quosep binary should start");

    assert!(
        output.status.success(),
        "quosep failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("backend: cpu.stabilizer"));
    let tex = fs::read_to_string(&report_path).expect("report should be generated");
    assert!(tex.contains(r"\usepackage{quantikz}"));
    assert!(tex.contains(r"\begin{quantikz}"));
    fs::remove_file(input_path).expect("temporary OpenQASM input should be removable");
    fs::remove_file(report_path).expect("temporary report should be removable");
}

#[test]
fn export_command_writes_openqasm_that_can_be_imported_again() {
    let output_path =
        std::env::temp_dir().join(format!("quosep-export-{}.qasm", std::process::id()));
    let output = Command::new(env!("CARGO_BIN_EXE_quosep"))
        .args([
            "export",
            "--example",
            "bell",
            "--format",
            "openqasm3",
            "--output",
        ])
        .arg(&output_path)
        .output()
        .expect("quosep binary should start");

    assert!(
        output.status.success(),
        "quosep failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let source = fs::read_to_string(&output_path).expect("OpenQASM output should be generated");
    assert!(source.starts_with("OPENQASM 3.0;"));
    assert!(source.contains("ctrl @ x"));
    assert!(source.contains("measure"));

    let validate = Command::new(env!("CARGO_BIN_EXE_quosep"))
        .args(["validate", "--input"])
        .arg(&output_path)
        .output()
        .expect("quosep binary should start");
    assert!(
        validate.status.success(),
        "exported OpenQASM could not be imported: {}",
        String::from_utf8_lossy(&validate.stderr)
    );
    fs::remove_file(output_path).expect("temporary OpenQASM output should be removable");
}

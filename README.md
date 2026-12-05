# Quosep CLI — quosep

This repository provides the `quosep` command-line entry point. It composes the platform's existing libraries; it does not reimplement circuit semantics, planning, execution, or report rendering.

## Status

QCI → QPlanner → QSim → QReport execution, QOpt → QProof proposal generation, QShrink → QSim failure-oracle reduction, and optional explicit QCUDA registration are implemented. Formatting, Clippy with warnings denied (including all-feature compilation), unit tests, and command-level end-to-end tests pass in [CI run 47486413291](https://github.com/quosep/cli/actions/runs/47486413291). CUDA hardware execution remains unverified; circuit inputs are currently built-in fixtures, not arbitrary files.

## Current integration milestone

The first execution workflow is:

1. Construct the built-in Bell circuit using QCI.
2. Validate it through QCI.
3. Ask QPlanner for a deterministic plan that preserves the requested execution mode.
4. Execute the selected backend through QSim's registry.
5. Pass the typed circuit, plan, and execution output to QReport's `platform-adapters` feature, which assembles the execution report and quantikz diagram.
6. Write the generated LaTeX source to the requested path.

A separate shrinking workflow demonstrates a caller-owned failure predicate evaluated by QSim:

```sh
quosep shrink --example measured-one --seed 42 --report shrink.tex
```

The predicate is "the first classical measurement bit is true". The oracle returns FAIL while that predicate remains true, PASS when it no longer holds, and INCONCLUSIVE if QSim cannot evaluate the candidate. QShrink removes unrelated work and reindexes unused qubits while preserving the predicate. This is a deterministic demonstration of the oracle contract, not a claim that a simulator bug was discovered.

A separate optimization workflow uses the pinned QOpt/QProof catalog:

```sh
quosep optimize propose --example redundant-x --report proposals.tex
```

It emits a deterministic `pauli.x.involution` proposal with local and circuit-context proof status and theorem metadata. It does not apply the candidate or mutate the source circuit.

The first example is deliberately built in. QCI currently defines the typed Rust IR but no general user-facing text parser or file interchange contract. The CLI therefore does not invent a JSON format or claim arbitrary circuit-file support. A versioned textual or Cap'n Proto boundary can be designed separately.

## Build

```sh
cargo build --release
cargo test --all-targets
```

## Commands

Validate the built-in example:

```sh
quosep validate --example bell
```

Run aggregated stabilizer shots and write a LaTeX report:

```sh
quosep run --example bell --mode shots --shots 1000 --seed 42 --report bell.tex
```

Run the unitary circuit through the dense state-vector reference backend:

```sh
quosep run --example bell --mode statevector --report bell-state.tex
```

Run one seeded measurement trajectory:

```sh
quosep run --example bell --mode trajectory --seed 42 --report bell-trajectory.tex
```

Explicitly select a built-in CPU backend (automatic selection is the default):

```sh
quosep run --example bell --mode statevector --backend cpu.statevector --report explicit.tex
```

Optional NVIDIA CUDA backend (requires a compatible NVIDIA driver and NVRTC runtime):

```sh
cargo run --release --features cuda -- run --example bell --mode statevector --backend nvidia.cuda.statevector --report cuda.tex
```

The CUDA feature is disabled by default. QCUDA supports state-vector execution only; QPlanner/QSim preflight rejects unsupported modes rather than falling back.

QReport defaults to quantikz and physics. Select braket instead by using the QReport library configuration in a future library/API integration; the CLI currently uses the library defaults.

## Component boundaries

- QCI owns the canonical circuit model and structural validation.
- QPlanner owns circuit profiling and backend selection.
- QSim owns execution and backend dispatch; quosep passes explicit backend IDs through QPlanner and QSim without fallback.
- QReport owns LaTeX generation and the optional typed adapters for QCI, QSim, QPlanner, QOpt, and QShrink.
- QOpt owns candidate generation; its pinned QProof catalog supplies proof-rule metadata.
- QShrink owns reduction and minimization guarantees; quosep supplies the failure oracle, implemented with QSim trajectory execution.
- QProof's Lean theorems remain the mathematical proof authority; QOpt exposes the pinned catalog's verified status and context theorem references.
- quosep owns argument parsing and workflow composition only.

The CLI does not silently fall back to a different backend, change exactness, or reinterpret a failed execution as a successful report.

## Scope and next integrations

This is still an early vertical slice, not the complete platform interface. Next steps are to define stable versioned artifact schemas across process/language boundaries, validate QCUDA on real hardware and measure it against CPU reference execution, and introduce a documented circuit interchange format before arbitrary file input. QOrchestrator and the Python SDK remain later stages.

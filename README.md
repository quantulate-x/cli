# Quosep CLI — quosep

This repository provides the `quosep` command-line entry point. It composes the platform's existing libraries; it does not reimplement circuit semantics, planning, execution, or report rendering.

## Status

QCI → QPlanner → QSim → QReport execution, QOpt → QProof proposal generation, explicit fingerprint-selected application, and proof-gated equality saturation, QShrink → QSim failure-oracle reduction, optional explicit QCUDA registration, and QCI-compatible OpenQASM 3 file import/export are implemented. OpenQASM support is limited to the documented straight-line subset in [quosep/openqasm3-layer](https://github.com/quosep/openqasm3-layer); this is not full OpenQASM 3 language support. The CLI formatting, Clippy, unit tests, and OpenQASM command-level end-to-end tests pass in [CI run 47597278704](https://github.com/quosep/cli/actions/runs/47597278704). CUDA hardware execution remains unverified.

## Current integration milestone

The external-circuit workflow is:

1. Read a UTF-8 OpenQASM 3 source file.
2. Import it through `openqasm3-layer` into canonical QCI.
3. Validate the circuit through QCI.
4. Ask QPlanner for a deterministic plan that preserves the requested execution mode.
5. Execute the selected backend through QSim's registry.
6. Pass the typed circuit, plan, and execution output to QReport's `platform-adapters` feature, which assembles the execution report and quantikz diagram.
7. Write the generated LaTeX source to the requested path.

The CLI also exports supported QCI circuits back to canonical OpenQASM 3 through the same adapter.

A separate shrinking workflow demonstrates a caller-owned failure predicate evaluated by QSim:

```sh
quosep shrink --example measured-one --seed 42 --report shrink.tex
```

The predicate is "the first classical measurement bit is true". The oracle returns FAIL while that predicate remains true, PASS when it no longer holds, and INCONCLUSIVE if QSim cannot evaluate the candidate. QShrink removes unrelated work and reindexes unused qubits while preserving the predicate. This is a deterministic demonstration of the oracle contract, not a claim that a simulator bug was discovered.

The optimization workflow has separate proposal and application stages:

```sh
quosep optimize propose --example redundant-x --report proposals.tex
quosep optimize apply --example redundant-x --output optimized.qasm --report optimized.tex
```

Each proposal line includes a 64-character candidate fingerprint. To apply only selected candidates, repeat `--candidate` with the fingerprints printed by `propose`:

```sh
quosep optimize propose --input circuit.qasm --report proposals.tex
quosep optimize apply --input circuit.qasm \
  --candidate <fingerprint-1> \
  --candidate <fingerprint-2> \
  --output selected.qasm --report selected.tex
```

The selection is resolved again against the exact input circuit and pinned proof catalog. Unknown or duplicate fingerprints, unverified candidates, candidates that overlap in their source operations, and rewrites that would discard source operation IDs are rejected as a whole. Unselected candidates are left untouched. With no `--candidate` arguments, `apply` retains the automatic bounded equality-saturation behavior.

`propose` emits deterministic candidates with local and circuit-context proof status, theorem metadata, and copyable fingerprints. With no `--candidate` arguments, `apply` uses QOpt's bounded equality-saturation adapter. When one or more fingerprints are supplied, QOpt applies exactly those candidates after revalidating them against the current input and pinned QProof catalog. In both modes, only rewrites with both proof statuses verified are admitted, and the original in-memory circuit is never mutated. The extracted QCI circuit is exported as OpenQASM 3. Reports record the proof-catalog revision, applied rewrite details, and per-output-operation provenance; automatic mode also records extraction cost and saturation/resource status. Reaching an iteration or graph budget is not presented as a global-optimality claim.

Apply the optimizer to an external OpenQASM 3 file:

```sh
quosep optimize apply --input circuit.qasm --output optimized.qasm --report optimized.tex
```

The current CLI uses the gate-count cost model and QOpt's bounded default saturation limits. Operation IDs are preserved by skipping rewrites that would collapse identified operations.

The CLI accepts external circuit files through the OpenQASM 3 adapter. The adapter converts supported source programs into canonical QCI and rejects constructs that cannot be represented without semantic loss. QCI remains the internal typed IR; the CLI does not introduce a private JSON circuit format.

## Build

```sh
cargo build --release
cargo test --all-targets
```

## Commands

Validate an external OpenQASM 3 file:

```sh
quosep validate --input circuit.qasm
```

Validate the built-in example:

```sh
quosep validate --example bell
```

Run an imported OpenQASM 3 circuit with aggregated stabilizer shots and write a LaTeX report:

```sh
quosep run --input circuit.qasm --mode shots --shots 1000 --seed 42 --report circuit.tex
```

Apply proof-verified optimization to the built-in fixture:

```sh
quosep optimize apply --example redundant-x --output optimized.qasm --report optimized.tex
```

Apply proof-verified optimization to an imported OpenQASM 3 circuit:

```sh
quosep optimize apply --input circuit.qasm --output optimized.qasm --report optimized.tex
```

Export the built-in Bell circuit as OpenQASM 3:

```sh
quosep export --example bell --format openqasm3 --output bell.qasm
```

Run the built-in Bell fixture and write a LaTeX report:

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
- QOpt owns proof-gated candidate generation and equality-saturation extraction; its pinned QProof catalog supplies proof-rule metadata. The CLI only composes this API and exports the extracted QCI circuit.
- QShrink owns reduction and minimization guarantees; quosep supplies the failure oracle, implemented with QSim trajectory execution.
- QProof's Lean theorems remain the mathematical proof authority; QOpt exposes the pinned catalog's verified status and context theorem references.
- quosep owns argument parsing and workflow composition only.

The CLI does not silently fall back to a different backend, change exactness, or reinterpret a failed execution as a successful report.

## Scope and next integrations

This is still an early vertical slice, not the complete platform interface. The current OpenQASM adapter supports only the QCI 1.0-compatible straight-line subset: fixed-size registers, supported gates and controls, constant numeric angle expressions, measurement with explicit classical destinations, reset, and barriers. Dynamic control flow, custom gate definitions, symbolic/runtime parameters, timing/pulse instructions, and other unsupported constructs are rejected. Next steps are cross-repository QCI conformance fixtures, broader language support as QCI semantics permit, stable versioned artifact schemas across process/language boundaries, and QCUDA validation on real hardware. QOrchestrator and the Python SDK remain later stages.

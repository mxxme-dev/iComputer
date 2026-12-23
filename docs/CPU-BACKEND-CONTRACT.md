
# Optional ARM64 backend contract

iComputer currently uses the checked Rust ARM64 interpreter, not a general
dynamic recompiler. The interpreter is the correctness oracle for a future
optional native backend. The test-only CPU module `backend_contract.rs` contains
a backend-neutral `SliceEngine` interface and `compare_with` differential
driver. It runs the existing scalar step dispatcher against the existing
bounded fast scalar slots. It does not generate native machine code, add
dependencies, change runtime execution, or make the guest a security sandbox.

Run the suite with:

    cargo test -p wineglass-runtime --lib backend_contract

The fixture constructs an independent synthetic linked object/type traversal
with genuine A64 field loads, bitfield/logical operations, CSET, BL and RET,
callee-save STP/LDP, a shared-memory worker, and varied entry/return budgets.
It compares the complete CPU state (including both halves of all FP/SIMD
registers, execution flags and stack pointer), guest memory, charged instruction
count, fault details, and scheduler deadline after each slice. It exercises
unmapped second-lane pair operations, ordered partial stores, rewritten code,
revoked code mappings, null branch targets, and stop-before import, callback,
native hooks, observer, atomic, system and reservation boundaries.

Contract for a candidate engine:

- The scheduler owns main/worker time slices, guest callback lifecycle and
  watchdog. Cap the candidate to the caller's remaining slots and the main
  scheduler deadline; stop before the next instruction when exhausted. Never
  round a guest instruction count up to a compiled block boundary.
- Do not execute synthetic import addresses, return sentinels, native hooks,
  unsupported system/atomic instructions or active callback/observer work.
  An ordinary branch may land there; return control to the existing scalar
  dispatcher before executing that boundary.
- Read guest instructions via checked memory, not arbitrary host addresses or
  masked/mirrored guest pointers. All writes, including partial pair stores,
  use existing mapping/ownership checks and invalidate code and exclusive
  reservation state. Validate translated block identity after map/write
  changes; no stale code at a reused guest address.
- Do not unwind a host exception or panic across a native callback interface.
  Preserve the scalar interpreter's exact fault location, LR, step charge
  and ordered memory/register effects; unresolved work falls back, not success.
- Synchronize integer/vector/FP/environment/stack/control state and preserve
  guest thread identity. First prove ordinary integer/control/checked-memory
  slices, then expand coverage. The fixture's small opcode admission predicate
  is only an explicit test scope, **not** a complete ISA validity decoder or a
  production policy.

The opt-in decoded-block interpreter experiment remains default-off
(`WINEGLASS_FAST_DECODED_BLOCKS`). On actual title loading, the 128-entry v1
cache produced millions of fresh decodes, around 15–20% slower on comparable
large callbacks despite positive coverage. Real steady gameplay decoded only
about 6.5% of charged instructions. An isolated 4,096-slot associative version
cut repeated compilation but remained slower on a scattered 4,096-block mixed
fixture. Its phase-gated variant reduced that overhead but still did not
establish a no-regression broad workload win. Neither experimental variant
was integrated. Tiny-loop throughput is not a whole-app FPS prediction.

Actual 17-second gameplay stalls corresponded to Unity's asset liveness
traversal over approximately 87,000 live objects plus concurrent worker
emulation. The work is real; skipping/caching graph results or silently
dropping scheduler work would change program behavior. The contract targets
the instruction patterns involved without embedding title assets or code.


## Exact optional mask-test leaf

`WINEGLASS_FAST_LEAF_MASK=1` enables a narrow normal-instruction accelerator
in bounded fast main/worker interpreter slices. It recognizes a compiler leaf
with a field read, bitfield and bitset checks, conditional dependent reads,
and RET. Immediate fields are decoded from the current guest instructions.
There is no fixed application PC, stored liveness result, external dependency,
or native code generation. It validates every byte of the complete leaf on
positive execution and declines to scalar for faults, short budgets, code
changes, null control transfers and existing execution hooks. The two
condition flag calculations, all affected registers and exact instruction
charge are preserved. A bounded cooldown uses ordinary scalar slices when
the leaf has negligible coverage.

Isolated native call-loop comparisons (with nonmatching native call/branch
hooks) yielded 2.07x direct-path, 2.40x dependent-read, and 2.15x mixed-path
throughput. Near-miss and unrelated fixtures were neutral (1.002x and 0.998x).
These are synthetic local measurements, not a game FPS claim. The actual
opt-in callback-PC telemetry adds `leaf_mask_calls`, `leaf_mask_steps` and
`leaf_mask_pct` for observed work only.

    cargo test -p wineglass-runtime --lib leaf_mask

Leave the flag off for ordinary builds until validation; disabling it retains
the original scalar slice specialization. The broad decoded-block flag
remains independent and default-off.

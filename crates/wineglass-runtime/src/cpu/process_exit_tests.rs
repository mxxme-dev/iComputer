use super::*;

const ABORT: u64 = 0x2000;
const EXIT: u64 = 0x2004;
const QSORT: u64 = 0x2008;

fn bl(pc: u64, target: u64) -> u32 {
    0x9400_0000 | (((target as i64 - pc as i64) / 4) as u32 & 0x03ff_ffff)
}

fn fixture() -> Machine {
    let mut memory = GuestMemory::new();
    memory.map_region(0x1000, 0x1000);
    memory.write_u32(0x1000, bl(0x1000, ABORT)).unwrap();
    // Returning X0 = 134 is *not* an abort.
    memory.write_u32(0x1040, 0xd65f_03c0).unwrap();
    memory.write_u32(0x1080, bl(0x1080, EXIT)).unwrap();
    memory.write_u32(0x10c0, bl(0x10c0, QSORT)).unwrap();
    let mut cpu = CpuState::new(0x1000, 0x1f00);
    cpu.x[30] = EXIT_SENTINEL;
    let imports = [(ABORT, "_abort"), (EXIT, "_exit"), (QSORT, "_qsort")]
        .into_iter()
        .map(|(stub_addr, name)| ResolvedImport {
            name: name.into(),
            library: None,
            stub_addr,
            known: true,
        })
        .collect();
    Machine::new(cpu, memory, StubRegistry::with_builtins(), imports)
}

#[test]
fn process_exit_is_not_callback_return_and_cannot_reenter_after_abort() {
    let mut m = fixture();
    for x0 in [0u64, 134, u64::MAX] {
        assert_eq!(m.call_guest_callback(0x1040, &[x0], &[], 12), Ok(x0 as i64));
    }
    let end = ExecError::GuestProcessExit {
        status: 134,
        call_site: 0x1004,
    };
    assert_eq!(
        m.call_guest_callback(0x1000, &[], &[], 12),
        Err(end.clone())
    );
    let stopped = m.steps;
    assert_eq!(m.call_guest_callback(0x1040, &[42], &[], 12), Err(end));
    assert_eq!(m.steps, stopped);
    assert_eq!(m.run_unlimited().unwrap().exit_code, 134);
    assert_eq!(m.steps, stopped);
}

#[test]
fn process_exit_preserves_whole_process_status_including_zero() {
    for status in [0i64, 7, 134] {
        let mut m = fixture();
        m.cpu.pc = 0x1080;
        m.cpu.x[0] = status as u64;
        assert_eq!(m.run(12).unwrap().exit_code, status);
        let stopped = m.steps;
        assert_eq!(
            m.call_guest_callback(0x1040, &[], &[], 12),
            Err(ExecError::GuestProcessExit {
                status,
                call_site: 0x1084
            })
        );
        assert_eq!(m.steps, stopped);
    }
}

#[test]
fn process_exit_in_qsort_comparator_abandons_copyback() {
    let mut m = fixture();
    m.memory.write_bytes(0x1300, &[2, 1]).unwrap();
    let result = m.call_guest_callback(0x10c0, &[0x1300, 2, 1, ABORT], &[], 100);
    assert_eq!(
        result,
        Err(ExecError::GuestProcessExit {
            status: 134,
            call_site: EXIT_SENTINEL
        })
    );
    assert_eq!(m.memory.read_bytes(0x1300, 2).unwrap(), [2, 1]);
}

#[test]
fn process_exit_from_worker_blocks_main_and_keeps_context() {
    let mut m = fixture();
    m.pthread_call("pthread_create", [0x1180, 0, 0x1000, 0, 0, 0, 0, 0], 0x1040)
        .unwrap();
    assert_eq!(m.cpu.x[0], 0);
    let id = m.memory.read_u64(0x1180).unwrap();
    m.next_thread_slice = 0;
    let fault = ExecError::GuestWorkerFault {
        thread: id,
        entry: 0x1000,
        error: Box::new(ExecError::GuestProcessExit {
            status: 134,
            call_site: 0x1004,
        }),
    };
    assert_eq!(
        m.call_guest_callback(0x1040, &[7], &[], 100),
        Err(fault.clone())
    );
    let steps = m.steps;
    assert_eq!(m.call_guest_callback(0x1040, &[7], &[], 100), Err(fault));
    assert_eq!(m.steps, steps);
}

//! Opt-in Subway Surfers 3.72.0 bootstrap progress diagnostics.
//! Exact guest BL call sites, checked against the loaded instructions.
//! Logs only bounded, static bootstrap identifiers from IL2CPP metadata;
//! arbitrary strings, exceptions, player data and network payloads are omitted.
use wineglass_runtime::{GuestMemory, Machine};

// Verified native branches in UnityFramework, mapped at 0x120000000.
// ExecuteItem itself is tail-called from ExecuteBootstrapStage. Its first
// MoveNext enters through a direct generic method-builder call instead.
#[derive(Clone, Copy)]
enum Event {
    Stage,
    Item,
    Progress,
    Failure,
}
const SITES: &[(u64, u64, Event)] = &[
    (0x125005444, 0x12500230c, Event::Stage),
    (0x1250066b8, 0x12500230c, Event::Stage),
    (0x1238197d0, 0x125003fb8, Event::Item),
    (0x125004338, 0x12500246c, Event::Progress),
    (0x125004808, 0x125002790, Event::Failure),
    (0x125004868, 0x125002790, Event::Failure),
];
// Static occurrence-only diagnostics for the same version's asynchronous
// AuthInitialization path. Every address below is a direct BL instruction,
// independently checked before enabling. No guest arguments, identity data,
// credentials, exception contents, or network payloads are read.
const AUTH_SITES: &[(u64, u64, &str)] = &[
    (0x1231ca954, 0x124eccacc, "task-run"),
    (0x1231ca548, 0x123244fd0, "initialize-user"),
    (0x123249f64, 0x123245094, "initialize-local"),
    (0x123249a3c, 0x124ff4850, "load-local"),
    // The actual FetchIdentity interface dispatch is indirect BLR.
    // These sites observe the directly called awaiter after dispatch.
    (0x124ff73c8, 0x123cae460, "fetch-identity-returned-task"),
    (0x124ff73fc, 0x123c86010, "fetch-identity-get-result"),
    (0x124ff7660, 0x124feef28, "identity-not-available"),
    (0x123249980, 0x123246108, "register-fallback"),
    (0x1232499ac, 0x124d25e28, "register-await-result"),
    (0x1232499d0, 0x124d242c4, "initialize-local-completed"),
    (0x12324a0b4, 0x124d242c4, "initialize-user-completed"),
    (0x1231ca614, 0x124d242c4, "worker-completed"),
    (0x1231caa04, 0x124d242c4, "bootstrap-auth-completed"),
];

// BootstrapStreamingAssets.DoExecute.MoveNext and its real Task.Run delegate.
// Direct branches verified against IL2CPP metadata and the codegen module table.
// No task contents, paths, preference values, or other guest arguments logged.
const STREAMING_SITES: &[(u64, u64, &str)] = &[
    (0x123202f64, 0x124eca314, "yield"),
    (0x123202f9c, 0x124d27a30, "yield-is-completed"),
    (0x12320318c, 0x12385e0b4, "yield-suspend"),
    (0x123202fc4, 0x124d27e48, "yield-get-result"),
    (0x1232030ac, 0x124ecc924, "task-run"),
    (0x1232030c8, 0x124d25d58, "task-is-completed"),
    (0x123203150, 0x1238568c0, "task-suspend"),
    (0x12522e8d4, 0x12522ea80, "asset-reader-initialize"),
    (0x12522e8ec, 0x122cc17cc, "asset-reader-allocate"),
    (0x12522e8f8, 0x124e88804, "asset-reader-construct"),
    (0x1232030d8, 0x124d25e28, "task-get-result"),
    (0x1232030fc, 0x124d242c4, "streaming-completed"),
    (0x123203234, 0x124d24460, "streaming-task-exception"),
];

// Real Task.Run -> ThreadPool scheduling path from mscorlib IL2CPP codegen.
// Direct BL sites only (virtual calls and tail branches deliberately omitted).
// Armed after StreamingAssets requests its task; no object/queue data logged.
const THREADPOOL_SITES: &[(u64, u64, &str)] = &[
    (0x124ec65dc, 0x124ec4f04, "task-construct"),
    (0x124ec65ec, 0x124ec665c, "schedule-and-start"),
    (0x124ebbbb0, 0x124ebbd3c, "queue-local-push"),
    (0x124ebbbd0, 0x124ebc2a4, "queue-global-enqueue"),
    (0x124ebbcac, 0x124ebc2a4, "queue-global-enqueue-retry"),
    (0x124ebbc40, 0x122d2ec58, "queue-request-counter-cas"),
    (0x122d33178, 0x122ce2130, "native-request-monitor"),
    (0x122d3317c, 0x122d31d94, "native-request-wake-worker"),
    (0x122d31f00, 0x122528e88, "native-worker-semaphore-signal"),
    (0x122ce21c0, 0x122d0f5ac, "native-monitor-create"),
    (0x122ce28d8, 0x122d0f5ac, "native-worker-create"),
    (0x122ce2b14, 0x122ce3984, "native-worker-dequeue-request"),
    (0x122ce2b2c, 0x122d1dc1c, "native-worker-managed-dispatch"),
    (0x122ce2c28, 0x122ce3694, "native-worker-idle-wait"),
    (0x124ebcf04, 0x124ebc76c, "managed-worker-dequeue"),
    (0x124ebcf78, 0x122d32f50, "managed-worker-request-more"),
    (0x124ebd0ac, 0x122d32738, "managed-worker-completion"),
];

// Real Tower game-data loading and bundled StreamingAssets fallback paths.
// Direct branches resolved from the IL2CPP metadata/codegen module tables.
// Log occurrence only, never inspect game data, user saves or error messages.
const TOWER_SITES: &[(u64, u64, &str)] = &[
    (0x123224eb8, 0x123224d1c, "start-game-data-load"),
    (0x123224f44, 0x124d25e28, "game-data-load-result"),
    (0x123225d80, 0x1232252d8, "get-game-data-and-manifest"),
    (0x123225de4, 0x123226224, "parse-raw-data"),
    (0x123225e40, 0x123588f34, "check-null-data"),
    (0x123225ecc, 0x123588e6c, "register-data-references"),
    (0x123225efc, 0x124d242c4, "data-handler-completed"),
    (0x123225fc4, 0x1232261b8, "parsing-exception-a"),
    (0x12322600c, 0x1232261b8, "parsing-exception-b"),
    (0x12322606c, 0x1232261b8, "parsing-exception-c"),
    (0x123226178, 0x124d24460, "data-handler-failed"),
    (0x125217364, 0x125217690, "archive-load-bundled-data"),
    (0x1252174e0, 0x125213aac, "archive-finalize-raw-data"),
    (0x1252266c4, 0x125211928, "fallback-previous-error"),
    (0x125226700, 0x12521ed30, "fallback-create-reader"),
    (0x125226714, 0x125217690, "fallback-load-bundled-data"),
    (0x1252267c8, 0x1252127fc, "fallback-load-error"),
    (0x12522680c, 0x125223ee4, "fallback-validate-data"),
    (0x1252268a4, 0x1252126ec, "fallback-mark-latest"),
    (0x12522696c, 0x1252127fc, "fallback-validation-error"),
    (0x12521a90c, 0x12521b658, "read-bundled-raw-data"),
    (0x12521a7a0, 0x1252127fc, "read-bundled-raw-error"),
    (0x1231c4420, 0x123224568, "synchronization-data-status"),
    (0x1231c4440, 0x1232245ac, "synchronization-failure-check"),
    (
        0x1231c4460,
        0x1232245bc,
        "synchronization-throw-stored-error",
    ),
    (0x1231c4488, 0x12321995c, "synchronization-prewarm"),
    (0x1231c44b4, 0x124d242c4, "synchronization-completed"),
    (0x1231c45fc, 0x124d24460, "synchronization-failed"),
];

// All these labels were observed as static literals in the game metadata.
// Unknown strings are not rendered, even if they look like identifiers.
const IDS: &[&str] = &[
    "AbTestingSetup",
    "ActivateGameObject",
    "AdManager",
    "AddressablesCacheClean",
    "AddressablesInitialize",
    "AppGenuineCheck",
    "AppStartup",
    "AssetManagerInitialize",
    "AssetsSyncPoint",
    "AuthInitialization",
    "AuthWithStore",
    "BuildStatusCheck",
    "CharacterLoading",
    "CheckAppUpdate",
    "BootstrapConsentCache",
    "ConsentDataInitialization",
    "ConsentFlowAgeGate",
    "ConsentFlowAssetsWait",
    "ConsentFlowDataConsent",
    "ConsentFlowLoading",
    "ConsentFlowUnload",
    "DismissSplash",
    "EditorPlatformCheck",
    "FetchServerData",
    "FinishProfile",
    "GameDataAndManifest",
    "GameDataOverrideCheck",
    "BootstrapGeolocationCheck",
    "HoverboardLoading",
    "InitializeNotifications",
    "ManagersBootstrapReady",
    "ManagersGameDataProcess",
    "ManagersInitialize",
    "ManagersReady",
    "ManagersSetup",
    "MarkSceneLoadHandler",
    "MinimumSpecCheck",
    "NotifyProfileLoaded",
    "PrepareSession",
    "BootstrapProcessExternalActions",
    "RequestIDFA",
    "RouteGeneration",
    "SanitizeProfile",
    "SetSessionDataInformation",
    "SetupServices",
    "ShowMainMenu",
    "StopWorkerQueue",
    "StreamingAssets",
    "Synchronization",
    "ThemeLoading",
    "TrackEnvironmentVariables",
    "TryRefreshAuthToken",
    "UnloadPendingAssets",
    "UserAttribution",
    "WaitForCharacterLoaded",
    "WaitForCharacterSystem",
    "WaitForMutators",
    "WaitForNativeLoadingTransition",
    "WaitForRoute",
    "WaitForWorkerQueue",
    "GameLoadComplete",
    "AppServices",
    "Addressables",
    "AssetManager",
    "ProfileManager",
    "DataConsent",
    "DataConsentUmp",
];
fn static_id(memory: &GuestMemory, object: u64) -> &'static str {
    let Some(pointer) = object
        .checked_add(0x10)
        .and_then(|a| memory.read_u64(a).ok())
    else {
        return "<unreadable>";
    };
    if pointer == 0 {
        return "<unset>";
    }
    let Some(len) = pointer
        .checked_add(0x10)
        .and_then(|a| memory.read_u32(a).ok())
    else {
        return "<unreadable>";
    };
    if len == 0 || len > 64 {
        return "<unlisted>";
    }
    let Some(bytes) = pointer
        .checked_add(0x14)
        .and_then(|a| memory.read_bytes(a, len as usize * 2).ok())
    else {
        return "<unreadable>";
    };
    IDS.iter()
        .copied()
        .find(|id| {
            id.len() == len as usize
                && id
                    .bytes()
                    .zip(bytes.chunks_exact(2))
                    .all(|(ascii, wide)| wide == [ascii, 0])
        })
        .unwrap_or("<unlisted>")
}
fn branch_matches(memory: &GuestMemory, site: u64, destination: u64) -> bool {
    let Ok(word) = memory.read_u32(site) else {
        return false;
    };
    if word & 0xfc00_0000 != 0x9400_0000 {
        return false;
    }
    let displacement = (((word & 0x03ff_ffff) << 6) as i32 >> 6) as i64 * 4;
    site.wrapping_add(displacement as u64) == destination
}

pub(super) fn install(machine: &mut Machine) {
    if std::env::var_os("WINEGLASS_TRACE_SUBWAY_BOOTSTRAP").as_deref()
        != Some(std::ffi::OsStr::new("1"))
    {
        return;
    }
    // A different version may have unrelated code at the same virtual address.
    // Arm only if every direct BL resolves to its exact verified destination.
    if !SITES
        .iter()
        .all(|&(at, dest, _)| branch_matches(&machine.memory, at, dest))
    {
        eprintln!("[bootstrap-trace] not armed: guest branch signatures differ");
        return;
    }
    let auth_armed = AUTH_SITES
        .iter()
        .all(|&(at, dest, _)| branch_matches(&machine.memory, at, dest));
    if !auth_armed {
        eprintln!("[bootstrap-trace] auth substeps not armed: guest branch signatures differ");
    }
    let streaming_armed = STREAMING_SITES
        .iter()
        .all(|&(at, dest, _)| branch_matches(&machine.memory, at, dest));
    if !streaming_armed {
        eprintln!("[bootstrap-trace] streaming substeps not armed: guest branch signatures differ");
    }
    let threadpool_armed = THREADPOOL_SITES
        .iter()
        .all(|&(at, dest, _)| branch_matches(&machine.memory, at, dest));
    if !threadpool_armed {
        eprintln!(
            "[bootstrap-trace] threadpool substeps not armed: guest branch signatures differ"
        );
    }
    let tower_armed = TOWER_SITES
        .iter()
        .all(|&(at, dest, _)| branch_matches(&machine.memory, at, dest));
    if !tower_armed {
        eprintln!("[bootstrap-trace] Tower substeps not armed: guest branch signatures differ");
    }
    let (mut sites, mut previous) = match machine.native_calls.take() {
        Some((sites, handler)) => (sites, Some(handler)),
        None => (vec![], None),
    };
    let previous_sites = sites.clone();
    sites.extend(SITES.iter().map(|s| s.0));
    if auth_armed {
        sites.extend(AUTH_SITES.iter().map(|s| s.0));
    }
    if streaming_armed {
        sites.extend(STREAMING_SITES.iter().map(|s| s.0));
    }
    if streaming_armed && threadpool_armed {
        sites.extend(THREADPOOL_SITES.iter().map(|s| s.0));
    }
    let mut threadpool_active = false;
    let mut threadpool_budget = 96u32;
    if tower_armed {
        sites.extend(TOWER_SITES.iter().map(|s| s.0));
    }
    let mut tower_budget = 160u32;
    let mut streaming_budget = 64u32;
    let mut auth_budget = 128u32;
    let mut budget = 320u32;
    machine.native_calls = Some((
        sites,
        Box::new(move |at, cpu, memory| {
            if budget > 0 {
                if let Some(&(_, _, event)) = SITES.iter().find(|s| s.0 == at) {
                    let (kind, item, state) = match event {
                        Event::Item => {
                            // ExecuteItem.MoveNext takes a value-type state machine
                            // pointer in x0. Its item field is at +0x28; state at +0.
                            let state = memory.read_u32(cpu.x[0]).ok().map(|s| s as i32);
                            let item = cpu.x[0]
                                .checked_add(0x28)
                                .and_then(|a| memory.read_u64(a).ok())
                                .unwrap_or(0);
                            ("item", item, state)
                        }
                        Event::Stage => ("stage", cpu.x[1], None),
                        Event::Progress => ("completed", cpu.x[1], None),
                        Event::Failure => ("failed", cpu.x[1], None),
                    };
                    budget -= 1;
                    eprintln!(
                        "[bootstrap-trace] {kind} id={} state={state:?} site={at:#x}",
                        static_id(memory, item)
                    );
                }
            }
            if auth_armed && auth_budget > 0 {
                if let Some(&(_, _, label)) = AUTH_SITES.iter().find(|s| s.0 == at) {
                    auth_budget -= 1;
                    eprintln!("[bootstrap-trace] auth step={label} site={at:#x}");
                }
            }
            if streaming_armed && streaming_budget > 0 {
                if let Some(&(_, _, label)) = STREAMING_SITES.iter().find(|s| s.0 == at) {
                    if label == "task-run" {
                        threadpool_active = true;
                    }
                    if matches!(label, "streaming-completed" | "streaming-task-exception") {
                        threadpool_active = false;
                    }
                    streaming_budget -= 1;
                    eprintln!("[bootstrap-trace] streaming step={label} site={at:#x}");
                }
            }
            if threadpool_armed && threadpool_active && threadpool_budget > 0 {
                if let Some(&(_, _, label)) = THREADPOOL_SITES.iter().find(|s| s.0 == at) {
                    threadpool_budget -= 1;
                    eprintln!("[bootstrap-trace] threadpool step={label} site={at:#x}");
                }
            }
            if tower_armed && tower_budget > 0 {
                if let Some(&(_, _, label)) = TOWER_SITES.iter().find(|s| s.0 == at) {
                    // Status polling may occur many times: do not consume the
                    // remaining budget on repeated checks before error paths.
                    if label != "synchronization-data-status" || tower_budget > 128 {
                        tower_budget -= 1;
                        eprintln!("[bootstrap-trace] tower step={label} site={at:#x}");
                    }
                }
            }
            // Diagnostic does not replace guest execution or mutate memory/CPU.
            // Preserve any earlier native optimization hook at the same site.
            if previous_sites.contains(&at) {
                if let Some(handler) = &mut previous {
                    return handler(at, cpu, memory);
                }
            }
            false
        }),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_known_static_labels_are_exposed() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        let object = 0x1000;
        let string = 0x1100;
        m.write_u64(object + 0x10, string).unwrap();
        let write = |m: &mut GuestMemory, s: &str| {
            let utf16: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
            m.write_u32(string + 0x10, (utf16.len() / 2) as u32)
                .unwrap();
            m.write_bytes(string + 0x14, &utf16).unwrap();
        };
        write(&mut m, "AddressablesInitialize");
        assert_eq!(static_id(&m, object), "AddressablesInitialize");
        write(&mut m, "arbitrary-text");
        assert_eq!(static_id(&m, object), "<unlisted>");
    }
}

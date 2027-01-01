"""What each API method answers, generated from the method table's output schemas.

Do not edit: `cargo xtask docs` rewrites this file, and a test fails when it is stale. A result is a
plain dict; these types name its keys for a type checker and an editor. A newer server may add keys, and
strings to a `Literal`. An `int` is a number the server keeps as an integer.
"""
from __future__ import annotations

from typing import Any, Dict, List, Literal, Optional, TypedDict, Union  # noqa: F401


class _A11yAuditResult(TypedDict):
    fail_on: Literal["error", "warning", "never"]
    findings: List[AuditFinding]
    level: Literal["aa", "aaa"]
    not_evaluated: List[A11yAuditResultNotEvaluatedItem]
    passed: bool
    source: str
    summary: Dict[str, int]


class A11yAuditResult(_A11yAuditResult, total=False):
    backend_used: str
    baseline: A11yAuditResultBaseline
    baseline_diff: A11yAuditResultBaselineDiff
    fallback_reason: str
    region: A11yAuditResultRegion
    scale: float
    truncated: A11yAuditResultTruncated


class A11yAuditResultBaseline(TypedDict):
    mode: Literal["record", "compare"]
    name: str


class A11yAuditResultBaselineDiff(TypedDict):
    fixed: List[Dict[str, Any]]
    new: List[Dict[str, Any]]
    unchanged: int


class A11yAuditResultNotEvaluatedItem(TypedDict):
    reason: str
    rule: str


class A11yAuditResultRegion(TypedDict):
    height: float
    width: float
    x: float
    y: float


class A11yAuditResultTruncated(TypedDict):
    omitted: int
    omitted_by_rule: Dict[str, int]
    total: int


class _A11yElementResult(TypedDict):
    ancestors: List[Dict[str, Any]]
    element: Optional[Dict[str, Any]]
    read_ms: int
    source: Literal["axserver", "ax", "uiautomator", "uiautomation"]
    x: float
    y: float


class A11yElementResult(_A11yElementResult, total=False):
    center: A11yElementResultCenter


class A11yElementResultCenter(TypedDict):
    x: float
    y: float


class _A11yTreeResult(TypedDict):
    nodes: int
    read_ms: int
    source: Literal["axserver", "ax", "uiautomator", "uiautomation"]
    total: int
    truncated: int


class A11yTreeResult(_A11yTreeResult, total=False):
    elements: List[Dict[str, Any]]
    scale: float
    tree: Dict[str, Any]


class AccessibilityResetResult(TypedDict):
    commands: List[str]
    fields: Dict[str, AccessibilityResetResultFieldsValue]


class _AccessibilityResetResultFieldsValue(TypedDict):
    needs_relaunch: bool
    note: Optional[str]
    rendered_in_captures: Optional[bool]
    supported: Union[bool, str]


class AccessibilityResetResultFieldsValue(_AccessibilityResetResultFieldsValue, total=False):
    value: Optional[Union[str, bool, float]]  # None or absent: no value


class _AccessibilityResult(TypedDict):
    commands: List[str]
    fields: Dict[str, AccessibilityResultFieldsValue]


class AccessibilityResult(_AccessibilityResult, total=False):
    blocking_prompt: AccessibilityResultBlockingPrompt


class AccessibilityResultBlockingPrompt(TypedDict):
    activity: str
    package: str


class _AccessibilityResultFieldsValue(TypedDict):
    needs_relaunch: bool
    note: Optional[str]
    rendered_in_captures: Optional[bool]
    supported: Union[bool, str]


class AccessibilityResultFieldsValue(_AccessibilityResultFieldsValue, total=False):
    value: Optional[Union[str, bool, float]]  # None or absent: no value


class _ActResult(TypedDict):
    accepted: bool
    action: str
    key: str
    offered: Optional[bool]
    window: int


class ActResult(_ActResult, total=False):
    at: ActResultAt
    ax_error: int
    backend_used: str
    custom_actions: List[str]
    gesture: str
    link: Optional[str]  # None or absent: no value
    may_have_run: bool
    no_tap: str
    note: str
    secure: bool
    settle: Dict[str, Any]
    system_alerts: Dict[str, Any]
    value: Optional[str]  # None or absent: no value
    verified: bool
    via: str
    warning: str


class ActResultAt(TypedDict):
    x: float
    y: float


class _AddFilesResult(TypedDict):
    added: List[AddFilesResultAddedItem]
    directory: str
    location: str
    note: str


class AddFilesResult(_AddFilesResult, total=False):
    commands: List[str]


class _AddFilesResultAddedItem(TypedDict):
    device_path: str
    format: str
    mime: str
    name: str
    path: str
    uri: Optional[str]


class AddFilesResultAddedItem(_AddFilesResultAddedItem, total=False):
    indexed: bool
    listed: bool
    replaced: bool
    scan: Optional[str]  # None or absent: no value


class _AddMediaResult(TypedDict):
    added: List[AddMediaResultAddedItem]


class AddMediaResult(_AddMediaResult, total=False):
    album: str
    commands: List[str]
    note: str


class _AddMediaResultAddedItem(TypedDict):
    format: str
    kind: str
    path: str


class AddMediaResultAddedItem(_AddMediaResultAddedItem, total=False):
    asset_id: Optional[str]  # None or absent: no value
    device_path: str
    indexed: Optional[bool]  # None or absent: no value
    name: str
    reason: str
    replaced: bool
    scan: Optional[str]  # None or absent: no value
    uri: Optional[str]  # None or absent: no value
    warning: str


class _Admission(TypedDict):
    predicted: AdmissionPredicted
    reasons: List[str]
    verdict: Literal["admit", "hold", "backoff"]


class Admission(_Admission, total=False):
    host_basis: str


class AdmissionPredicted(TypedDict, total=False):
    admissible: int
    boot_cpu_pct: float
    boot_memory_bytes: int
    costs: List[Dict[str, Any]]
    cpu_idle_pct: Optional[Dict[str, Any]]  # None or absent: no value
    devices: int
    idle_cpu_pct: float
    idle_memory_bytes: int
    load: Optional[Dict[str, Any]]  # None or absent: no value
    memory_available_bytes: Optional[Dict[str, Any]]  # None or absent: no value
    memory_used_pct: Optional[Dict[str, Any]]  # None or absent: no value
    subject: str


class _AlarmsResult(TypedDict):
    alarms: List[AlarmsResultAlarmsItem]
    backend_used: Literal["native", "stock"]
    count: int
    package: Optional[str]


class AlarmsResult(_AlarmsResult, total=False):
    fallback_reason: str


class _AlarmsResultAlarmsItem(TypedDict):
    alarm_type: str
    package: str
    wakeup: bool


class AlarmsResultAlarmsItem(_AlarmsResultAlarmsItem, total=False):
    flags: int
    operation: str
    repeat_interval_ms: int
    tag: str
    trigger_in_ms: int
    window_ms: int


class _AndroidTestResult(TypedDict):
    assumption_failures: int
    backend_used: Literal["native", "stock"]
    devices: List[AndroidTestResultDevicesItem]
    duration_ms: int
    ending: AndroidTestResultEnding
    errors: int
    failures: int
    ignored: int
    install_ms: int
    instrumentation: str
    list_ms: int
    ok: int
    passed: bool
    results: List[AndroidTestResultResultsItem]
    status: Literal["passed", "failed", "no_tests"]
    summary: str
    tests: int


class AndroidTestResult(_AndroidTestResult, total=False):
    fallback_reason: str
    notes: List[str]


class _AndroidTestResultDevicesItem(TypedDict):
    device: str
    runs: int
    tests: int


class AndroidTestResultDevicesItem(_AndroidTestResultDevicesItem, total=False):
    lost: str


class AndroidTestResultEnding(TypedDict):
    kind: Literal["completed"]


_AndroidTestResultResultsItem = TypedDict("_AndroidTestResultResultsItem", {
    "class": "str",
    "code": "int",
    "current": "int",
    "duration_ms": "int",
    "status": "Literal[\"ok\", \"failure\", \"error\", \"ignored\", \"assumption_failure\"]",
    "test": "str",
})


class AndroidTestResultResultsItem(_AndroidTestResultResultsItem, total=False):
    stack: str


class ApkCheckResult(TypedDict):
    device: Optional[ApkCheckResultDevice]
    files: List[str]
    findings: List[ApkCheckResultFindingsItem]
    not_checked: List[ApkCheckResultNotCheckedItem]
    package: Optional[str]
    verdict: Literal["will_fail", "may_fail", "nothing_found"]
    version_code: Optional[int]
    version_name: Optional[str]


class ApkCheckResultDevice(TypedDict):
    abis: List[str]
    api: Optional[int]
    installed: Optional[bool]
    page_size: Optional[int]


class _ApkCheckResultFindingsItem(TypedDict):
    code: str
    file: str
    message: str
    severity: Literal["will_fail", "may_fail"]


class ApkCheckResultFindingsItem(_ApkCheckResultFindingsItem, total=False):
    libraries: List[str]


class _ApkCheckResultNotCheckedItem(TypedDict):
    check: Literal["abis", "page_size", "splits", "api_level", "signature", "version_name"]
    reason: str


class ApkCheckResultNotCheckedItem(_ApkCheckResultNotCheckedItem, total=False):
    file: str


class AppCompatResult(TypedDict):
    bundle_id: Optional[str]
    changes: List[AppCompatResultChangesItem]
    count: int


class AppCompatResult2(TypedDict):
    action: str
    app_killed: bool
    bundle_id: str
    changes: List[AppCompatResult2ChangesItem]


class AppCompatResult2ChangesItem(TypedDict):
    already: bool
    change: str
    name: Optional[str]
    result: str


class AppCompatResultChangesItem(TypedDict):
    disabled: bool
    enable_since_target_sdk: Optional[int]
    id: int
    logging_only: bool
    name: Optional[str]
    overridable: bool
    override: Optional[bool]


class _AppExportResult(TypedDict):
    access: str
    bundle_id: str
    device: str
    dropped: List[str]
    identity: Dict[str, Any]
    parts: List[AppExportResultPartsItem]
    secrets: List[Dict[str, Any]]
    summary: Dict[str, Any]
    to: str


class AppExportResult(_AppExportResult, total=False):
    build: Optional[str]  # None or absent: no value
    left_out: List[str]
    version: Optional[str]  # None or absent: no value


class _AppExportResultPartsItem(TypedDict):
    bytes: int
    files: int
    kind: str
    layout: str
    path: str


class AppExportResultPartsItem(_AppExportResultPartsItem, total=False):
    name: str


_AppImportResult = TypedDict("_AppImportResult", {
    "applied": "List[str]",
    "bundle_id": "str",
    "device": "str",
    "exported_from": "str",
    "from": "str",
    "installed": "bool",
    "skipped": "List[str]",
})


class AppImportResult(_AppImportResult, total=False):
    build: Optional[str]  # None or absent: no value
    uid: int
    version: Optional[str]  # None or absent: no value


class _AppInfoResult(TypedDict):
    backend_used: Literal["native", "stock"]
    build: Optional[str]
    bundle_id: str
    debuggable: bool
    deep_links: List[str]
    install_time: Optional[str]
    platform: Literal["android", "ios"]
    signing: AppInfoResultSigning
    version: Optional[str]


class AppInfoResult(_AppInfoResult, total=False):
    apk: Optional[str]  # None or absent: no value
    associated_domains: List[str]
    entitlements: Dict[str, Any]
    executable: Optional[str]  # None or absent: no value
    fallback_reason: str
    hidden: Optional[bool]  # None or absent: no value
    intent_filters: List[AppInfoResultIntentFiltersItem]
    launcher_activities: List[str]
    min_sdk: Optional[int]  # None or absent: no value
    minimum_os: Optional[str]  # None or absent: no value
    name: Optional[str]  # None or absent: no value
    sdk: Optional[str]  # None or absent: no value
    suspended: Optional[bool]  # None or absent: no value
    target_sdk: Optional[int]  # None or absent: no value
    update_time: Optional[str]  # None or absent: no value
    url_schemes: List[str]


class AppInfoResultIntentFiltersItem(TypedDict):
    actions: List[str]
    activity: str
    authorities: List[str]
    auto_verify: bool
    categories: List[str]
    mime_types: List[str]
    paths: List[str]
    schemes: List[str]


class AppInfoResultSigning(TypedDict, total=False):
    cdhash: Optional[str]  # None or absent: no value
    certificates: List[AppInfoResultSigningCertificatesItem]
    identifier: Optional[str]  # None or absent: no value
    kind: Literal["adhoc", "certificate", "unsigned"]
    scheme: Optional[str]  # None or absent: no value
    team_id: Optional[str]  # None or absent: no value


class AppInfoResultSigningCertificatesItem(TypedDict):
    sha256: str


class AppLinksResult(TypedDict):
    backend_used: Literal["stock", "native"]
    commands: List[str]
    links: AppLinksResultLinks


class AppLinksResultLinks(TypedDict):
    domains: List[AppLinksResultLinksDomainsItem]
    id: Optional[str]
    package: str
    signatures: List[str]
    users: List[AppLinksResultLinksUsersItem]


class _AppLinksResultLinksDomainsItem(TypedDict):
    domain: str
    state: str


class AppLinksResultLinksDomainsItem(_AppLinksResultLinksDomainsItem, total=False):
    error: Optional[str]  # None or absent: no value
    last_checked: Optional[str]  # None or absent: no value
    mode: Optional[str]  # None or absent: no value
    override: bool
    registered: bool
    site_approval: str
    updating: bool
    user_approval: str


class AppLinksResultLinksUsersItem(TypedDict):
    disabled: List[str]
    enabled: List[str]
    link_handling_allowed: Optional[bool]
    user: float


class _AppOpsResult(TypedDict):
    backend_used: Literal["native", "stock"]
    bundle_id: str


class AppOpsResult(_AppOpsResult, total=False):
    changed: bool
    fallback_reason: str
    mode: str
    op: str
    ops: List[AppOpsResultOpsItem]
    previous_mode: str
    scope: Optional[Literal["uid", "package"]]  # None or absent: no value


class AppOpsResultOpsItem(TypedDict):
    detail: Optional[str]
    mode: str
    op: str
    scope: Optional[Literal["uid", "package"]]


class _AppStateResult(TypedDict):
    backend_used: Literal["native", "stock"]
    bundle_id: str
    pid: Optional[int]
    running: bool
    state: Literal["foreground", "background", "suspended", "terminated"]
    suspended: Optional[bool]


class AppStateResult(_AppStateResult, total=False):
    fallback_reason: str


class _AppearanceResult(TypedDict):
    mode: str


class AppearanceResult(_AppearanceResult, total=False):
    backend_used: Literal["native", "stock"]
    fallback_reason: str
    following: bool


class _AppleCheck(TypedDict):
    items: List[AppleCheckItemsItem]
    matches: List[SdkMatch]
    mismatches: int
    platform: Literal["ios"]
    updates: int


class AppleCheck(_AppleCheck, total=False):
    errors: List[str]
    note: str
    published_unknown: str
    scoped_by: Literal["os", "SIMEE_APPLE_OSES"]
    scoped_to: List[Literal["ios", "tvos", "watchos", "visionos"]]
    xcodes: List[XcodeFirstRun]


class _AppleCheckItemsItem(TypedDict):
    id: str
    installed: Optional[str]
    kind: Literal["xcode", "sim_runtime"]
    status: Literal["up_to_date", "update", "ahead", "unknown"]


class AppleCheckItemsItem(_AppleCheckItemsItem, total=False):
    channel: str
    fix: str
    newest: Dict[str, Any]
    reason: str


class _AppleInventory(TypedDict):
    device_sets: List[AppleInventoryDeviceSetsItem]
    items: List[AppleInventoryItemsItem]
    mismatches: List[SdkMatch]
    platform: Literal["ios"]
    totals: Dict[str, AppleInventoryTotalsValue]


class AppleInventory(_AppleInventory, total=False):
    bytes: int
    developer_dir: Dict[str, Any]
    errors: List[str]
    helpers: List[AppleInventoryHelpersItem]
    scoped_by: Literal["os", "SIMEE_APPLE_OSES"]
    scoped_to: List[Literal["ios", "tvos", "watchos", "visionos"]]
    xcode_select: Optional[str]  # None or absent: no value


class _AppleInventoryDeviceSetsItem(TypedDict):
    exists: bool
    path: str
    sources: List[str]


class AppleInventoryDeviceSetsItem(_AppleInventoryDeviceSetsItem, total=False):
    booted: int
    devices: int
    error: str


AppleInventoryHelpersItem = TypedDict("AppleInventoryHelpersItem", {
    "for": "str",
    "found": "bool",
    "name": "str",
    "path": "Optional[str]",
    "version": "Optional[str]",
})


class _AppleInventoryItemsItem(TypedDict):
    id: str
    in_use: Optional[bool]
    in_use_by: List[str]
    kind: Literal["xcode", "sim_runtime", "sim_device", "ios_golden"]
    managed: bool
    path: Optional[str]
    referenced_by: List[Dict[str, Any]]


class AppleInventoryItemsItem(_AppleInventoryItemsItem, total=False):
    bytes: int
    device_specific: Optional[bool]  # None or absent: no value
    image_kind: Optional[str]  # None or absent: no value
    image_path: Optional[str]  # None or absent: no value
    last_used_unix: int
    note: str
    revision: Optional[str]  # None or absent: no value


class _AppleInventoryTotalsValue(TypedDict):
    count: int


class AppleInventoryTotalsValue(_AppleInventoryTotalsValue, total=False):
    bytes: int


class AppsResult(TypedDict):
    apps: List[Dict[str, Any]]
    backend_used: str
    installed: int


class _AudioCaptureStartResult(TypedDict):
    capture_id: str
    started: Dict[str, Any]


class AudioCaptureStartResult(_AudioCaptureStartResult, total=False):
    permission: AudioCaptureStartResultPermission
    warning: str


class AudioCaptureStartResultPermission(TypedDict):
    name: str
    note: Optional[str]
    state: Literal["granted", "likely_missing", "unknown"]


class AudioCaptureStopResult(TypedDict, total=False):
    channels: int
    dbfs: float
    degraded: AudioCaptureStopResultDegraded
    dropped_frames: int
    duration_ms: int
    error: str
    format: Optional[str]  # None or absent: no value
    frames: int
    gap_count: int
    gaps: List[AudioCaptureStopResultGapsItem]
    path: Optional[str]  # None or absent: no value
    peak: float
    peak_hz: Optional[float]  # None or absent: no value
    permission: AudioCaptureStopResultPermission
    rms: float
    sample_rate: int
    silence_ms: int
    warning: str


class AudioCaptureStopResultDegraded(TypedDict):
    failures: int
    message: str
    since_ms: int


class AudioCaptureStopResultGapsItem(TypedDict):
    duration_ms: int
    start_ms: int


class AudioCaptureStopResultPermission(TypedDict):
    name: str
    note: Optional[str]
    state: Literal["granted", "likely_missing", "unknown"]


class AudioEventResult(TypedDict):
    backend: Literal["guest_agent"]
    held: bool
    kind: str
    limits: List[str]
    platform: Literal["android"]
    request: AudioEventResultRequest
    sent: str


class _AudioEventResultRequest(TypedDict):
    action: Literal["request", "abandon"]


class AudioEventResultRequest(_AudioEventResultRequest, total=False):
    gain: str
    usage: str


class AudioMuteResult(TypedDict):
    muted: bool


class AudioStateResult(TypedDict):
    host_devices: Optional[List[Dict[str, Any]]]
    muted: bool
    settings: Optional[Dict[str, Any]]


class AudioSynthesizeResult(TypedDict):
    cached: bool
    duration_ms: int
    engine: Literal["espeak-ng"]
    path: str
    rate: int
    voice: str


class AudioTranscribeResult(TypedDict):
    duration_ms: int
    elapsed_ms: int
    language: Optional[str]
    model: str
    path: str
    sample_rate: int
    segments: List[AudioTranscribeResultSegmentsItem]
    text: str


class AudioTranscribeResultSegmentsItem(TypedDict):
    end_ms: int
    start_ms: int
    text: str


class AudioWaitResult(TypedDict):
    at_ms: Optional[int]
    device: str
    duration_ms: Optional[int]
    loudest_dbfs: float
    matched: bool
    min_ms: int
    peak: float
    peak_dbfs: float
    peak_hz: Optional[float]
    platform: Literal["android", "ios"]
    rms_dbfs: float
    threshold_dbfs: float
    until: Literal["sound", "silence", "tone"]
    waited_ms: int
    warning: Optional[str]


class _AuditFinding(TypedDict):
    criterion: str
    fingerprint: str
    message: str
    node: str
    rule: str
    severity: Literal["error", "warning", "info"]


class AuditFinding(_AuditFinding, total=False):
    contrast: AuditFindingContrast
    size: List[int]


class AuditFindingContrast(TypedDict):
    background: str
    foreground: str
    ratio: float
    required: float


class _BackgroundAppResult(TypedDict):
    backend_used: Literal["native", "stock"]
    bundle_id: str
    killed: bool
    pid: Optional[int]
    pressed_home: bool
    running: bool
    state: Literal["foreground", "background", "suspended", "terminated"]
    suspended: Optional[bool]
    waited_ms: int
    was: str


class BackgroundAppResult(_BackgroundAppResult, total=False):
    fallback_reason: str
    note: str


class BacklightResult(TypedDict):
    backend_used: Literal["native"]
    on: bool


class BatteryResult(TypedDict):
    ac: bool
    health: str
    level: int
    present: bool
    status: str


class BiometricResult(TypedDict):
    enrolled: bool
    enrolled_before: int
    enrolled_count: int
    finger_id: int
    pin_entries: int
    taps: List[str]
    touches: int


class _BiometricResult2(TypedDict):
    action: str


class BiometricResult2(_BiometricResult2, total=False):
    already: bool
    enrolled: bool
    enrolled_before: int
    enrolled_count: int
    face: bool
    finger_id: int
    note: str


class BlePeripheralResult(TypedDict):
    address: Optional[str]
    backend_used: Literal["native"]
    central: Optional[str]
    group: Optional[str]
    name: Optional[str]
    services: List[BlePeripheralResultServicesItem]
    state: Literal["off", "starting", "advertising", "connected", "rejoining", "failed"]
    subscribed: List[str]


class BlePeripheralResultServicesItem(TypedDict):
    characteristics: List[BlePeripheralResultServicesItemCharacteristicsItem]
    uuid: str


class BlePeripheralResultServicesItemCharacteristicsItem(TypedDict):
    properties: List[str]
    uuid: str
    value: str


class _Body(TypedDict):
    data: str
    encoding: Literal["utf8", "base64"]
    size: int
    truncated: bool


class Body(_Body, total=False):
    content_type: str
    decoded: str


class _BootManyResult(TypedDict):
    all_s: float
    concurrency: int
    devices: List[BootManyResultDevicesItem]
    failed: int
    unsettled: int


class BootManyResult(_BootManyResult, total=False):
    admission: Admission
    canceled: bool
    cloned: List[BootManyResultClonedItem]
    concurrency_why: str
    lower_memory: BootManyResultLowerMemory
    pacing: Pacing
    parked: int
    project_file: str
    question: BootManyResultQuestion
    warning: str


class BootManyResultClonedItem(TypedDict):
    clone_s: float
    device: str
    name: str


class _BootManyResultDevicesItem(TypedDict):
    device: str


class BootManyResultDevicesItem(_BootManyResultDevicesItem, total=False):
    boot_s: float
    busiest: List[Busy]
    console_port: int
    done_s: float
    error: str
    park_error: str
    parked: Parked
    serial: str
    settle_error: str
    settle_s: float
    settled: bool
    started_s: float


class BootManyResultLowerMemory(TypedDict):
    on: bool
    why: str


class BootManyResultQuestion(TypedDict):
    answers: List[BootManyResultQuestionAnswersItem]
    parameter: str
    running: List[str]
    text: str


class BootManyResultQuestionAnswersItem(TypedDict):
    lower_memory: str
    text: str


class BootResult(TypedDict, total=False):
    admission: Admission
    background_cpu_pct: Optional[float]  # None or absent: no value
    background_cpu_s: float
    boot_s: float
    busiest: List[Dict[str, Any]]
    cpu_pct: Optional[float]  # None or absent: no value
    cpu_s: float
    device: str
    foreground_cpu_pct: Optional[float]  # None or absent: no value
    lower_memory: Dict[str, Any]
    pacing: Pacing
    procs: int
    profile: Dict[str, Any]
    project_file: str
    question: Dict[str, Any]
    settle_error: str
    settle_s: float
    settled: bool
    waited_s: float
    was_booted: bool


class Bounds(TypedDict):
    height: int
    width: int
    x: int
    y: int


class _BuildAppResult(TypedDict):
    built: bool
    command: List[str]
    duration_ms: int
    output: str
    output_truncated: bool
    status: Literal["built", "failed", "timeout", "no_artifact"]
    target_os: Optional[Literal["ios", "tvos", "watchos", "visionos", "android"]]
    tool: Literal["xcode", "gradle", "bazel"]


class BuildAppResult(_BuildAppResult, total=False):
    artifact: str
    artifacts: List[str]
    errors: List[str]
    exit_code: int


class Busy(TypedDict):
    cpu_pct: float
    name: Optional[str]
    pid: int


class _ButtonResult(TypedDict):
    backend_used: str


class ButtonResult(_ButtonResult, total=False):
    fallback_reason: str


class CaDebugStateResultItem(TypedDict):
    id: int
    label: str
    on: Any
    option: str


class _CameraLink(TypedDict):
    device: str
    facing: Literal["back", "front"]
    platform: str
    source: str
    state: Literal["linked", "saved", "relinked", "unsaved", "off", "source missing", "permission missing"]


class CameraLink(_CameraLink, total=False):
    fix: str
    live: Optional[str]  # None or absent: no value
    name: str


class _CameraLinkResult(TypedDict):
    applied: Literal["live", "at_boot"]
    device: str
    links: List[CameraLink]


class CameraLinkResult(_CameraLinkResult, total=False):
    name: str
    note: str


class _CameraSourcesResult(TypedDict):
    permission: CameraSourcesResultPermission
    ready: CameraSourcesResultReady
    sources: List[CameraSourcesResultSourcesItem]


class CameraSourcesResult(_CameraSourcesResult, total=False):
    cameras_error: str


class CameraSourcesResultPermission(TypedDict):
    action: Literal["none", "ask", "open-settings", "reset-and-ask"]
    fix: Optional[str]
    responsible: Optional[CameraSourcesResultPermissionResponsible]
    status: str


class CameraSourcesResultPermissionResponsible(TypedDict):
    bundle_id: Optional[str]
    is_self: bool
    name: str
    path: str


class CameraSourcesResultReady(TypedDict):
    android: CameraSourcesResultReadyAndroid
    ios: CameraSourcesResultReadyIos


class CameraSourcesResultReadyAndroid(TypedDict):
    ready: bool


class _CameraSourcesResultReadyIos(TypedDict):
    ready: bool


class CameraSourcesResultReadyIos(_CameraSourcesResultReadyIos, total=False):
    error: str
    shim: str


class _CameraSourcesResultSourcesItem(TypedDict):
    kind: str
    name: str
    source: str
    virtual: bool


class CameraSourcesResultSourcesItem(_CameraSourcesResultSourcesItem, total=False):
    description: str
    formats: List[Dict[str, Any]]
    manufacturer: Optional[str]  # None or absent: no value
    model: Optional[str]  # None or absent: no value
    supported: bool
    transport: Optional[str]  # None or absent: no value


class CameraUnlinkResult(TypedDict):
    applied: Literal["live", "at_boot"]
    device: str
    links: List[CameraLink]
    now: List[CameraUnlinkResultNowItem]
    unlinked: List[str]


class CameraUnlinkResultNowItem(TypedDict):
    facing: str
    source: str


class _CarPrepareResult(TypedDict):
    files: List[str]
    missing: List[CarPrepareResultMissingItem]
    package: str
    steps: List[CarPrepareResultStepsItem]
    version: str


class CarPrepareResult(_CarPrepareResult, total=False):
    backend_used: str
    fallback_reason: str


class CarPrepareResultMissingItem(TypedDict):
    kind: str
    wanted: str


class CarPrepareResultStepsItem(TypedDict):
    detail: str
    status: str
    step: str


class _CarStartResult(TypedDict):
    dpi: int
    forward: str
    forward_port: int
    handshake: str
    headless: bool
    input: str
    pid: int
    resolution: str
    serial: str
    server_restarted: bool
    steps: List[str]


class CarStartResult(_CarStartResult, total=False):
    redir_fallback: str


class CarStopResult(TypedDict):
    forward_removed: bool
    pid: int
    was_running: bool


class CarplayResult(TypedDict):
    display: str
    height: float
    width: float


class _CellularResult(TypedDict):
    data: Optional[str]
    voice: Optional[str]


class CellularResult(_CellularResult, total=False):
    rssi: int


class _CertInstallResult(TypedDict):
    already: bool
    installed: bool
    label: str
    sha256: str
    store: Literal["system", "user"]
    subject: str


class CertInstallResult(_CertInstallResult, total=False):
    file: str
    note: str


class _CertRemoveResult(TypedDict):
    label: str
    removed: List[CertRemoveResultRemovedItem]
    sha256: str
    subject: str


class CertRemoveResult(_CertRemoveResult, total=False):
    note: str


class _CertRemoveResultRemovedItem(TypedDict):
    store: Literal["system", "user"]


class CertRemoveResultRemovedItem(_CertRemoveResultRemovedItem, total=False):
    file: str


class _CertsResult(TypedDict):
    certs: List[CertsResultCertsItem]
    inspection_ca: CertsResultInspectionCa
    notes: List[str]
    platform: Literal["android", "ios"]
    system: int
    user: int


class CertsResult(_CertsResult, total=False):
    overlay: bool
    system_store: str


class _CertsResultCertsItem(TypedDict):
    expired: bool
    expires: str
    is_ca: bool
    issuer: str
    label: str
    not_after: int
    not_before: int
    removable: bool
    sha256: str
    simee: bool
    store: Literal["system", "user"]
    subject: str


class CertsResultCertsItem(_CertsResultCertsItem, total=False):
    added: bool
    declared: Optional[bool]  # None or absent: no value
    disabled: Optional[bool]  # None or absent: no value
    file: Optional[str]  # None or absent: no value


class CertsResultInspectionCa(TypedDict):
    expires: Optional[str]
    known_sha256: List[str]
    present: bool
    sha256: Optional[str]
    subject: Optional[str]
    trusted: Optional[bool]


class _ClipboardGetResult(TypedDict):
    text: str


class ClipboardGetResult(_ClipboardGetResult, total=False):
    types: List[str]
    url: str


class ClipboardSetResult(TypedDict, total=False):
    unparked: bool
    warning: str


class ClockResult(TypedDict):
    auto_time: Optional[bool]
    commands: List[str]
    epoch_s: int
    host_epoch_s: int
    skew_s: int
    time_zone: Optional[str]
    utc_offset: Optional[str]
    utc_offset_s: Optional[int]


class _CloneResult(TypedDict):
    available: bool
    device_type_id: str
    form_factor: Optional[str]
    name: str
    platform: Literal["ios", "android"]
    runner: Optional[Literal["stock", "simee"]]
    runtime_id: str
    state: str
    sub_platform: Optional[str]
    udid: str


class CloneResult(_CloneResult, total=False):
    admission: Admission
    backend_used: str
    fallback_reason: str
    relocated: CloneResultRelocated


class _CloneResultRelocated(TypedDict):
    checkpointed: int
    files: int
    links: int
    relocate_s: float
    verified: int


class CloneResultRelocated(_CloneResultRelocated, total=False):
    checkpoint_failed: List[str]
    reindexed: List[str]


class _ConnectionsResultItem(TypedDict):
    local: str
    pid: Optional[int]
    process: str
    protocol: str
    remote: str
    state: str


class ConnectionsResultItem(_ConnectionsResultItem, total=False):
    bytes_in: int
    bytes_out: int
    host: str
    opened: int
    uid: int


class ConnectionsResultItem2(TypedDict):
    addresses: List[str]
    answered: Optional[int]
    asked: Optional[int]
    cnames: List[str]
    id: int
    kind: str
    name: str
    rcode: Optional[str]
    type: str


class _ConnectivityResult(TypedDict):
    airplane: Optional[bool]
    backend_used: Literal["native", "stock"]
    bluetooth: Optional[bool]
    commands: List[str]
    data: Optional[bool]
    location: Optional[bool]
    nfc: Optional[bool]
    wifi: Optional[bool]


class ConnectivityResult(_ConnectivityResult, total=False):
    fallback_reason: str


class ContainersResultItem(TypedDict):
    bundle: Optional[str]
    bundle_bytes: Optional[int]
    bundle_id: str
    data: Optional[str]
    data_bytes: Optional[int]


class _ContentResult(TypedDict):
    action: Literal["query", "insert", "update", "delete", "call"]
    backend_used: Literal["native", "stock"]
    command: str
    uri: str


class ContentResult(_ContentResult, total=False):
    bundle: Optional[Dict[str, Optional[str]]]  # None or absent: no value
    columns: List[str]
    count: int
    fallback_reason: str
    output: str
    result: Optional[str]  # None or absent: no value
    rows: List[Dict[str, Optional[str]]]


class _ContentSizeResult(TypedDict):
    size: Optional[str]


class ContentSizeResult(_ContentSizeResult, total=False):
    backend_used: Literal["native", "stock"]
    commands: List[str]
    fallback_reason: str
    font_scale: Optional[float]  # None or absent: no value
    shared_scale_with: List[str]


class _ContrastCheckResult(TypedDict):
    failing: int
    scale: float
    scale_source: Literal["param", "device", "assumed"]


class ContrastCheckResult(_ContrastCheckResult, total=False):
    appearances: Dict[str, Dict[str, Any]]
    checked: int
    findings: List[Finding]
    height: float
    path: str
    png: str
    restored: Literal["light", "dark"]
    width: float


class _CrashAppResult(TypedDict):
    backend_used: Literal["native", "stock"]
    bundle_id: str
    crashed: bool
    pid: int
    report: Optional[str]
    signal: str
    state: str
    waited_ms: int


class CrashAppResult(_CrashAppResult, total=False):
    fallback_reason: str
    note: str


class _CrashReportsResult(TypedDict):
    pending: Optional[bool]
    reports: List[str]
    unreported: List[CrashReportsResultUnreportedItem]


class CrashReportsResult(_CrashReportsResult, total=False):
    details: List[Dict[str, Any]]
    pending_unknown: str


class _CrashReportsResultItem(TypedDict):
    at: Optional[str]
    kind: Literal["crash", "watchdog", "anr", "native_crash", "incomplete"]
    package: Optional[str]
    pid: Optional[int]
    process: Optional[str]
    summary: Optional[str]
    tag: Optional[str]


class CrashReportsResultItem(_CrashReportsResultItem, total=False):
    path: str
    report: str


class CrashReportsResultUnreportedItem(TypedDict):
    pid: int
    process: str
    reason: str


class _CreateResult(TypedDict):
    available: bool
    device_type_id: str
    form_factor: Optional[str]
    name: str
    platform: Literal["ios", "android"]
    runner: Optional[Literal["stock", "simee"]]
    runtime_id: str
    state: str
    sub_platform: Optional[str]
    udid: str


class CreateResult(_CreateResult, total=False):
    admission: Admission
    backend_used: str
    device_picked: str
    fallback_reason: str
    system_image_picked: str


class _CtrlproxyResult(TypedDict):
    backend_used: Literal["native", "stock"]


class CtrlproxyResult(_CtrlproxyResult, total=False):
    action: Literal["install", "enable", "status", "remove"]
    adopted: bool
    answering: bool
    apk: str
    bound: bool
    changed: bool
    device_id: Optional[str]  # None or absent: no value
    disabled: bool
    enabled: bool
    fallback_reason: str
    host_bundle_id: Optional[str]  # None or absent: no value
    installed: Optional[Union[bool, List[str]]]  # None or absent: no value
    log: Optional[str]  # None or absent: no value
    pid: Optional[int]  # None or absent: no value
    port: Optional[int]  # None or absent: no value
    probe_error: Optional[str]  # None or absent: no value
    probe_port: Optional[int]  # None or absent: no value
    runner_bundle_id: Optional[str]  # None or absent: no value
    running: bool
    services: List[str]
    services_before: List[str]
    starting: bool
    state: Literal["missing", "installed", "enabled", "bound", "answering", "version_mismatch"]
    stopped: bool
    supported_commands: Optional[int]  # None or absent: no value
    uninstalled: bool
    version_code: Optional[int]  # None or absent: no value
    version_mismatch: bool
    version_name: Optional[str]  # None or absent: no value
    waited_ms: int
    was_starting: bool
    ws_url: Optional[str]  # None or absent: no value


class DbExecResult(TypedDict):
    app: Literal["untouched", "stopped"]
    changes: Optional[int]
    columns: List[str]
    note: str
    rows: List[List[Any]]
    running: Optional[bool]
    through: Literal["sqlite_locking"]
    truncated: bool


class DbListResultItem(TypedDict):
    bytes: int
    container: str
    empty: Optional[bool]
    name: str
    path: str
    readable: Optional[bool]
    wal_bytes: Optional[int]


class _DbQueryResult(TypedDict):
    columns: List[str]
    row_count: int
    rows: List[List[Any]]
    token: Optional[str]
    truncated: bool


class DbQueryResult(_DbQueryResult, total=False):
    note: str
    other_sets: int


class DbQueryResult2(TypedDict):
    token: str
    unchanged: bool


class _DbTablesResultItem(TypedDict):
    columns: List[DbTablesResultItemColumnsItem]
    name: Optional[str]
    sql: Optional[str]
    type: Optional[str]


class DbTablesResultItem(_DbTablesResultItem, total=False):
    entities: List[str]


class _DbTablesResultItemColumnsItem(TypedDict):
    default: Any
    name: Any
    not_null: bool
    pk: int
    type: Any


class DbTablesResultItemColumnsItem(_DbTablesResultItemColumnsItem, total=False):
    attribute: str
    attribute_type: Optional[str]  # None or absent: no value
    relationship: str


class DeleteResult(TypedDict, total=False):
    teardown: List[Dict[str, Any]]
    unlinked: List[str]


class DemoListResult(TypedDict):
    benchmarks: str
    clips: List[DemoListResultClipsItem]
    dir: str
    invalid: int


class _DemoListResultClipsItem(TypedDict):
    path: str


class DemoListResultClipsItem(_DemoListResultClipsItem, total=False):
    duration_s: float
    error: str
    feature: str
    needs: List[Literal["macos", "ios-simulator", "android-emulator", "synthetic"]]
    steps: int
    synthetic: bool
    title: str


class _DemoRenderResult(TypedDict):
    clip: str
    duration_ms: int
    duration_s: float
    fps: float
    frames: int
    height: float
    quality: Literal["draft", "final"]
    renderer: Literal["software"]
    state: Literal["planned", "finished"]
    warnings: List[str]
    width: float


class DemoRenderResult(_DemoRenderResult, total=False):
    bytes: int
    path: str
    rendered: int


class Device(TypedDict):
    available: bool
    device_type_id: str
    form_factor: Optional[str]
    name: str
    platform: Literal["ios", "android"]
    runner: Optional[Literal["stock", "simee"]]
    runtime_id: str
    state: str
    sub_platform: Optional[str]
    udid: str


class DeviceDiagnoseResult(TypedDict):
    device: str
    findings: List[DeviceDiagnoseResultFindingsItem]
    name: str
    state: str
    status: Literal["ok", "warn", "fail"]


class DeviceDiagnoseResultFindingsItem(TypedDict):
    evidence: Any
    finding: str
    fix: Optional[Union[DeviceDiagnoseResultFindingsItemFix, DeviceDiagnoseResultFindingsItemFix2, DeviceDiagnoseResultFindingsItemFix3]]
    id: str
    status: Literal["ok", "info", "warn", "fail"]


class DeviceDiagnoseResultFindingsItemFix(TypedDict):
    command: str
    kind: Literal["command"]


class DeviceDiagnoseResultFindingsItemFix2(TypedDict):
    kind: Literal["method"]
    method: str
    params: Dict[str, Any]


class DeviceDiagnoseResultFindingsItemFix3(TypedDict):
    doc: str
    kind: Literal["doc"]


class _DeviceFinishResult(TypedDict):
    custom: bool
    device: str
    finish: str


class DeviceFinishResult(_DeviceFinishResult, total=False):
    swatches: List[DeviceFinishResultSwatchesItem]


class DeviceFinishResult2(TypedDict):
    body: str
    name: str
    swatches: List[DeviceFinishResult2SwatchesItem]


class DeviceFinishResult2SwatchesItem(TypedDict):
    back: str
    frame: str
    id: str
    label: str


class DeviceFinishResult3(TypedDict):
    bodies: List[DeviceFinishResult3BodiesItem]


class DeviceFinishResult3BodiesItem(TypedDict):
    form_factor: str
    id: str
    name: str
    platform: str


class DeviceFinishResultSwatchesItem(TypedDict):
    back: str
    frame: str
    id: str
    label: str


class _DeviceIncidentsResult(TypedDict):
    incidents: List[DeviceIncidentsResultIncidentsItem]


class DeviceIncidentsResult(_DeviceIncidentsResult, total=False):
    note: str


class _DeviceIncidentsResultIncidentsItem(TypedDict):
    detection: Literal["watched_process_exit", "discovery_miss", "adb_transport_failure", "adb_server_reset", "serial_reuse"]
    device: str
    id: str
    observed_at_ms: int
    recovery: DeviceIncidentsResultIncidentsItemRecovery
    updated_at_ms: int


class DeviceIncidentsResultIncidentsItem(_DeviceIncidentsResultIncidentsItem, total=False):
    avd_name: str
    last_adb_state: str
    last_frame: str
    output_tail: str
    output_unavailable: Literal["adopted"]
    process_exit: DeviceIncidentsResultIncidentsItemProcessExit
    replacement_device: str
    runtime: DeviceIncidentsResultIncidentsItemRuntime
    session: DeviceIncidentsResultIncidentsItemSession


class _DeviceIncidentsResultIncidentsItemProcessExit(TypedDict):
    code: Optional[int]


class DeviceIncidentsResultIncidentsItemProcessExit(_DeviceIncidentsResultIncidentsItemProcessExit, total=False):
    signal: str


class _DeviceIncidentsResultIncidentsItemRecovery(TypedDict):
    attempts: List[DeviceIncidentsResultIncidentsItemRecoveryAttemptsItem]
    policy: DeviceIncidentsResultIncidentsItemRecoveryPolicy


class DeviceIncidentsResultIncidentsItemRecovery(_DeviceIncidentsResultIncidentsItemRecovery, total=False):
    outcome: Literal["recovered", "exhausted", "not_attempted"]


class DeviceIncidentsResultIncidentsItemRecoveryAttemptsItem(TypedDict):
    attempt: int
    outcome: Literal["failed", "succeeded"]


class DeviceIncidentsResultIncidentsItemRecoveryPolicy(TypedDict):
    max_attempts: int
    on_loss: bool


class _DeviceIncidentsResultIncidentsItemRuntime(TypedDict):
    identifier: str


class DeviceIncidentsResultIncidentsItemRuntime(_DeviceIncidentsResultIncidentsItemRuntime, total=False):
    root: str
    root_there: bool


class DeviceIncidentsResultIncidentsItemSession(TypedDict):
    has_received_heartbeat: bool
    heartbeat_timeout_ms: int
    last_heartbeat_ms: int
    session: str
    state: Literal["recovering", "active", "awaiting_device", "released"]


class _DeviceLeaseResult(TypedDict):
    action: str
    device: str


class DeviceLeaseResult(_DeviceLeaseResult, total=False):
    held: bool
    holder: Optional[DeviceLeaseResultHolder]  # None or absent: no value
    last_action_ms_ago: Optional[int]  # None or absent: no value
    observers: int
    observing: bool
    previous: Optional[DeviceLeaseResultPrevious]  # None or absent: no value
    quiet: bool
    released: bool
    restored: List[DeviceLeaseResultRestoredItem]
    waited_ms: int


class DeviceLeaseResultHolder(TypedDict):
    expires_in_s: int
    owner: str
    persist: bool


class DeviceLeaseResultPrevious(TypedDict):
    expires_in_s: int
    owner: str
    persist: bool


class _DeviceLeaseResultRestoredItem(TypedDict):
    device: str
    restored: List[str]
    unfollowed: bool


class DeviceLeaseResultRestoredItem(_DeviceLeaseResultRestoredItem, total=False):
    diverged: int
    error: str


class _DeviceResourcesResult(TypedDict):
    backend_used: Literal["native", "stock"]
    changed: List[str]
    resources: Dict[str, DeviceResourcesResultResourcesValue]


class DeviceResourcesResult(_DeviceResourcesResult, total=False):
    fallback_reason: str


class DeviceResourcesResultResourcesValue(TypedDict):
    about: str
    parts: Dict[str, str]
    state: Literal["on", "off", "mixed", "missing"]


class _DeviceSnapshotResult(TypedDict):
    action: str
    device: str


class DeviceSnapshotResult(_DeviceSnapshotResult, total=False):
    added: List[str]
    apps: List[str]
    bytes: int
    capture_ms: int
    clean: bool
    count: int
    deleted: bool
    dir: str
    failed: List[Dict[str, Any]]
    foreground: Optional[str]  # None or absent: no value
    ignored: List[str]
    kept_rows: List[str]
    kind: str
    missing: List[str]
    name: str
    os: str
    restore_ms: int
    settings_deleted: int
    settings_path: str
    settings_put: int
    settings_rows: int
    snapshots: List[DeviceSnapshotResultSnapshotsItem]
    time_ms: int
    total_bytes: int


class _DeviceSnapshotResultSnapshotsItem(TypedDict):
    bytes: int
    name: str


class DeviceSnapshotResultSnapshotsItem(_DeviceSnapshotResultSnapshotsItem, total=False):
    apps: List[str]
    error: str
    foreground: Optional[str]  # None or absent: no value
    kind: str
    os: str
    settings_rows: int
    time_ms: int


class _DeviceTypesResultItem(TypedDict):
    form_factor: Optional[str]
    identifier: str
    model: str
    name: str
    platform: str
    product_family: str
    screen_height: float
    screen_scale: float
    screen_width: float


class DeviceTypesResultItem(_DeviceTypesResultItem, total=False):
    families: List[str]


class DevicesPartialResult(TypedDict):
    devices: List[DevicesPartialResultDevicesItem]
    missing: List[DevicesPartialResultMissingItem]


class _DevicesPartialResultDevicesItem(TypedDict):
    available: bool
    device_type_id: str
    form_factor: Optional[str]
    name: str
    platform: Literal["ios", "android"]
    runner: Optional[Literal["stock", "simee"]]
    runtime_id: str
    state: str
    sub_platform: Optional[str]
    udid: str


class DevicesPartialResultDevicesItem(_DevicesPartialResultDevicesItem, total=False):
    boot_blocker: str
    displays: List[DevicesPartialResultDevicesItemDisplaysItem]
    golden: DevicesPartialResultDevicesItemGolden
    lease: Optional[Lease]  # None: nobody holds the device. Absent: the leases couldn't be read, so take it as held.
    links: List[Dict[str, Any]]
    parked: bool
    parked_since: Optional[str]  # None or absent: no value
    remote: bool


class DevicesPartialResultDevicesItemDisplaysItem(TypedDict):
    height: Optional[float]
    kind: str
    name: str
    on: bool
    scale: Optional[float]
    width: Optional[float]


class DevicesPartialResultDevicesItemGolden(TypedDict):
    created_unix: int
    runtime: str
    runtime_build: str
    xcode: Optional[str]


class DevicesPartialResultMissingItem(TypedDict):
    error: str
    platform: Literal["ios", "android"]


class _DevicesResultItem(TypedDict):
    available: bool
    device_type_id: str
    form_factor: Optional[str]
    name: str
    platform: Literal["ios", "android"]
    runner: Optional[Literal["stock", "simee"]]
    runtime_id: str
    state: str
    sub_platform: Optional[str]
    udid: str


class DevicesResultItem(_DevicesResultItem, total=False):
    boot_blocker: str
    displays: List[DevicesResultItemDisplaysItem]
    golden: DevicesResultItemGolden
    lease: Optional[Lease]  # None: nobody holds the device. Absent: the leases couldn't be read, so take it as held.
    links: List[Dict[str, Any]]
    parked: bool
    parked_since: Optional[str]  # None or absent: no value
    remote: bool


class DevicesResultItemDisplaysItem(TypedDict):
    height: Optional[float]
    kind: str
    name: str
    on: bool
    scale: Optional[float]
    width: Optional[float]


class DevicesResultItemGolden(TypedDict):
    created_unix: int
    runtime: str
    runtime_build: str
    xcode: Optional[str]


class _DevicesUsageResult(TypedDict):
    available: bool
    devices: List[Usage]
    host: Dict[str, Any]
    samples: int
    simee: Usage
    window_s: Rate


class DevicesUsageResult(_DevicesUsageResult, total=False):
    reason: str


class _DevtoolsResult(TypedDict):
    host: DevtoolsResultHost


class DevtoolsResult(_DevtoolsResult, total=False):
    panel: str
    panels: List[DevtoolsResultPanelsItem]
    snapshot: Dict[str, Any]


class _DevtoolsResultHost(TypedDict):
    age_ms: int
    pid: int


class DevtoolsResultHost(_DevtoolsResultHost, total=False):
    version: int


class DevtoolsResultPanelsItem(TypedDict):
    id: str
    name: str
    published: bool
    summary: str


class DisplayDensityResult(TypedDict):
    commands: List[str]
    dpi: Optional[int]
    override_dpi: Optional[int]
    override_resolution: Optional[str]
    physical_dpi: Optional[int]
    physical_resolution: Optional[str]
    resolution: Optional[str]


class _DisplayProfileResult(TypedDict):
    available: DisplayProfileResultAvailable
    backend_used: Literal["native", "stock"]
    commands: List[str]
    cutout: Optional[str]
    force_dark: Optional[bool]
    nav_mode: Optional[str]
    previous: DisplayProfileResultPrevious


class DisplayProfileResult(_DisplayProfileResult, total=False):
    fallback_reason: str
    oem: str


class DisplayProfileResultAvailable(TypedDict):
    cutout: Optional[List[str]]
    nav_mode: Optional[List[str]]


class DisplayProfileResultPrevious(TypedDict):
    cutout: Optional[str]
    nav_mode: Optional[str]


class _DoctorResult(TypedDict):
    arch: str
    chip: DoctorResultChip
    directories: List[DoctorResultDirectoriesItem]
    encoder: DoctorResultEncoder
    features: List[DoctorResultFeaturesItem]
    findings: List[DoctorResultFindingsItem]
    floors: List[Dict[str, Any]]
    health: Optional[Dict[str, Any]]
    hypervisor: Dict[str, Any]
    macos: DoctorResultMacos
    os: Literal["mac_os", "linux", "windows"]
    summary: DoctorResultSummary
    volumes: List[DoctorResultVolumesItem]
    xcode: DoctorResultXcode


class DoctorResult(_DoctorResult, total=False):
    recommended: DoctorResultRecommended


class DoctorResultChip(TypedDict):
    cpu: Optional[str]
    family: Optional[str]
    model: Optional[str]
    translated: Optional[bool]


class DoctorResultDirectoriesItem(TypedDict):
    name: str
    path: Optional[str]
    set_by: str


class DoctorResultEncoder(TypedDict):
    encoder: Optional[str]
    h264: bool
    reason: Optional[str]


class DoctorResultFeaturesItem(TypedDict):
    id: str
    name: str
    on: bool
    platform: str
    reason: str


class DoctorResultFindingsItem(TypedDict):
    area: str
    finding: str
    fix: Optional[Union[DoctorResultFindingsItemFix, DoctorResultFindingsItemFix2, DoctorResultFindingsItemFix3]]
    id: str
    status: Literal["ok", "info", "warn", "fail"]


class DoctorResultFindingsItemFix(TypedDict):
    command: str
    kind: Literal["command"]


class DoctorResultFindingsItemFix2(TypedDict):
    kind: Literal["method"]
    method: str
    params: Dict[str, Any]


class DoctorResultFindingsItemFix3(TypedDict):
    doc: str
    kind: Literal["doc"]


class DoctorResultMacos(TypedDict):
    build: Optional[str]
    version: Optional[str]


class DoctorResultRecommended(TypedDict):
    fix: Optional[Union[DoctorResultRecommendedFix, DoctorResultRecommendedFix2, DoctorResultRecommendedFix3]]
    host_class: str
    instead: Optional[str]
    settings: List[DoctorResultRecommendedSettingsItem]
    stock_equivalent: Optional[str]
    supported: Optional[bool]
    why: Optional[str]


class DoctorResultRecommendedFix(TypedDict):
    command: str
    kind: Literal["command"]


class DoctorResultRecommendedFix2(TypedDict):
    kind: Literal["method"]
    method: str
    params: Dict[str, Any]


class DoctorResultRecommendedFix3(TypedDict):
    doc: str
    kind: Literal["doc"]


class DoctorResultRecommendedSettingsItem(TypedDict):
    after_fix: Any
    applied_by_default: bool
    evidence: Union[DoctorResultRecommendedSettingsItemEvidence, DoctorResultRecommendedSettingsItemEvidence2, DoctorResultRecommendedSettingsItemEvidence3]
    fix: Optional[Union[DoctorResultRecommendedSettingsItemFix, DoctorResultRecommendedSettingsItemFix2, DoctorResultRecommendedSettingsItemFix3]]
    key: Literal["accel", "gpu", "renderer_source", "x11_libs", "external_memory", "guest_egl", "huge_pages", "memory_mb", "cores", "devices_that_fit"]
    overridden_by: Optional[str]
    pinned: Optional[DoctorResultRecommendedSettingsItemPinned]
    status: Literal["ok", "info", "warn", "fail"]
    value: Any
    why: str


class DoctorResultRecommendedSettingsItemEvidence(TypedDict):
    doc: str
    kind: Literal["measured"]


DoctorResultRecommendedSettingsItemEvidence2 = TypedDict("DoctorResultRecommendedSettingsItemEvidence2", {
    "from": "str",
    "kind": "Literal[\"probe\"]",
})


DoctorResultRecommendedSettingsItemEvidence3 = TypedDict("DoctorResultRecommendedSettingsItemEvidence3", {
    "from": "str",
    "kind": "Literal[\"estimate\"]",
})


class DoctorResultRecommendedSettingsItemFix(TypedDict):
    command: str
    kind: Literal["command"]


class DoctorResultRecommendedSettingsItemFix2(TypedDict):
    kind: Literal["method"]
    method: str
    params: Dict[str, Any]


class DoctorResultRecommendedSettingsItemFix3(TypedDict):
    doc: str
    kind: Literal["doc"]


class DoctorResultRecommendedSettingsItemPinned(TypedDict):
    differs: bool
    file: str
    value: Any
    why: Optional[str]


class DoctorResultSummary(TypedDict):
    fail: int
    info: int
    ok: int
    platform: Literal["android", "ios", "all"]
    ready: bool
    warn: int


class DoctorResultVolumesItem(TypedDict):
    case_sensitive: Optional[bool]
    clones: Optional[bool]
    exec: Optional[bool]
    free_bytes: Optional[int]
    fsync: Optional[bool]
    holes: Optional[bool]
    kind: Optional[str]
    largest_device: Optional[DoctorResultVolumesItemLargestDevice]
    locks: Optional[Literal["work", "refused", "shared"]]
    modes: Optional[bool]
    network: Optional[bool]
    path: str
    problem: Optional[str]
    punch: Optional[bool]
    rename: Optional[bool]
    sockets: Optional[bool]
    uses: List[Literal["avd", "sdk", "state", "cache"]]
    write_bytes_per_s: Optional[int]


class DoctorResultVolumesItemLargestDevice(TypedDict):
    bytes: int
    name: str


class DoctorResultXcode(TypedDict):
    build: Optional[str]
    developer_dir: Optional[str]
    installed: Optional[List[XcodeFirstRun]]
    reason: Optional[str]
    selected_by: Optional[str]
    tried: Optional[List[Dict[str, Any]]]
    version: Optional[str]


class _DragAndDropResult(TypedDict):
    distance: float
    duration_ms: int
    hold_ms: int
    release_hold_ms: int


class DragAndDropResult(_DragAndDropResult, total=False):
    system_alerts: Dict[str, Any]
    target: Dict[str, Any]


class DragPathResult(TypedDict, total=False):
    system_alerts: Dict[str, Any]


class DuResult(TypedDict):
    bytes: int


class _EnvironmentResult(TypedDict):
    device: str
    environment: str
    environments: List[EnvironmentResultEnvironmentsItem]
    on: bool
    settings: Dict[str, Any]


class EnvironmentResult(_EnvironmentResult, total=False):
    contrast_ratio: float
    gait: EnvironmentResultGait
    paused_at: float
    screen_nits: float
    shade_contrast_ratio: float
    summary: str
    sun_elevation_deg: float
    sun_lux: float
    sunfleck_contrast_ratio: float
    surround_ratio: float


class EnvironmentResultEnvironmentsItem(TypedDict):
    label: str
    name: str
    summary: str


class EnvironmentResultGait(TypedDict):
    cadence: float
    hold: str
    speed_m_s: float
    step_hz: float
    stride_hz: float


class _ExecResult(TypedDict):
    pid: Optional[int]
    stderr: str
    stdout: str


class ExecResult(_ExecResult, total=False):
    exit_code: Optional[int]  # None or absent: no value
    truncated: bool


class _ExploreResult(TypedDict):
    app: str


class ExploreResult(_ExploreResult, total=False):
    coverage: ExploreResultCoverage
    current: Optional[str]  # None or absent: no value
    dry_run: bool
    duration_ms: int
    found: int
    holds: int
    interactions: int
    new_screens: List[str]
    new_transitions: int
    plan: List[ExploreResultPlanItem]
    screens: List[str]
    stopped: str
    transitions: List[ExploreResultTransitionsItem]


class ExploreResultCoverage(TypedDict):
    found: int
    percent: int
    pressed: int


class ExploreResultPlanItem(TypedDict):
    label: Optional[str]
    leads_to: Optional[str]
    method: str
    params: Dict[str, Any]
    score: float


_ExploreResultTransitionsItem = TypedDict("_ExploreResultTransitionsItem", {
    "ended": "Optional[str]",
    "from": "str",
    "holds": "bool",
    "id": "int",
    "to": "str",
})


class ExploreResultTransitionsItem(_ExploreResultTransitionsItem, total=False):
    error: str


class _ExportResult(TypedDict):
    captures: ExportResultCaptures
    device: str
    dropped: List[str]
    guest_identity: Dict[str, Any]
    identity: Dict[str, Any]
    links: List[LinkHint]
    resume: str
    secrets: List[Dict[str, Any]]
    summary: Dict[str, Any]
    to: str


class ExportResult(_ExportResult, total=False):
    left_out: List[str]


class ExportResultCaptures(TypedDict):
    disks: bool
    ram: bool


class _ExternalDisplayResult(TypedDict):
    carplay: bool
    display: str
    on: bool
    sizes: List[str]


class ExternalDisplayResult(_ExternalDisplayResult, total=False):
    backend_used: str
    fallback_reason: str
    height: int
    scale: float
    width: int


class _FailuresWatchResult(TypedDict):
    cursor: str
    failures: List[FailuresWatchResultFailuresItem]


class FailuresWatchResult(_FailuresWatchResult, total=False):
    incomplete: str
    missed_possible: bool
    rebooted: bool


class _FailuresWatchResultFailuresItem(TypedDict):
    at: str
    kind: Literal["crash", "anr", "native_crash", "watchdog"]
    package: Optional[str]
    pid: Optional[int]
    process: Optional[str]
    report: str
    summary: Optional[str]
    tag: str


class FailuresWatchResultFailuresItem(_FailuresWatchResultFailuresItem, total=False):
    path: str


class FarmCeilingResult(TypedDict):
    android: Optional[int]
    android_boots: Optional[int]
    android_vcpus: Optional[int]
    by_form_factor: Dict[str, int]
    ceiling: Optional[int]
    ios: Optional[int]
    ios_boots: Optional[int]
    sleep_hold: str


class _FarmDevice(TypedDict):
    id: str


class FarmDevice(_FarmDevice, total=False):
    cpu_pct: Optional[Rate]  # None or absent: no value
    footprint_bytes: Optional[int]  # None or absent: no value
    form_factor: Optional[str]  # None or absent: no value
    kind: Optional[Literal["simulator", "emu", "emulator"]]  # None or absent: no value
    name: str
    platform: Optional[str]  # None or absent: no value
    vcpus: Optional[int]  # None or absent: no value


class FarmStatusResult(TypedDict):
    ceiling: Optional[int]
    devices: List[FarmDevice]
    dir: Optional[str]
    headroom: List[FarmStatusResultHeadroomItem]
    limits: List[FarmStatusResultLimitsItem]
    queue: List[FarmStatusResultQueueItem]
    recordings: Optional[FarmStatusResultRecordings]
    running: int
    sleep_hold: Optional[FarmStatusResultSleepHold]


class FarmStatusResultHeadroomItem(TypedDict):
    admissible: int
    booted: Optional[int]
    form_factor: str
    held: Optional[int]
    platform: str
    reasons: List[str]
    reusable: Optional[int]
    verdict: Literal["admit", "hold", "backoff"]


class FarmStatusResultLimitsItem(TypedDict):
    limit: int
    remaining: int
    scope: str
    used: int


class _FarmStatusResultQueueItem(TypedDict):
    devices: List[str]
    method: str
    pid: int
    position: int
    state: Literal["waiting", "booting"]
    subject: str
    waited_s: float


class FarmStatusResultQueueItem(_FarmStatusResultQueueItem, total=False):
    booting_s: float


class FarmStatusResultRecordings(TypedDict):
    backlog: FarmStatusResultRecordingsBacklog
    bytes: int
    dir: str
    kept_bytes: int
    quota: int
    recordings: int


class FarmStatusResultRecordingsBacklog(TypedDict):
    bytes: int
    ceiling: int
    recordings: int


class _FarmStatusResultSleepHold(TypedDict):
    held: bool
    setting: Literal["auto", "never"]


class FarmStatusResultSleepHold(_FarmStatusResultSleepHold, total=False):
    error: str
    pid: int
    since: int


class _FaultResult(TypedDict):
    commands: List[str]
    kind: str
    state: FaultResultState


class FaultResult(_FaultResult, total=False):
    already: bool
    ballast_bytes: int
    bucket: str
    inactive: Optional[bool]  # None or absent: no value
    memory_mb: int
    note: str
    on: bool
    profile: str
    results: List[Dict[str, Any]]
    steps: List[str]


class _FaultResultState(TypedDict):
    active: List[str]
    always_finish_activities: Optional[bool]
    ballast_bytes: Optional[int]
    battery_saver: Optional[bool]
    data_readonly: Optional[bool]
    data_saver: Optional[bool]
    doze: Optional[bool]
    idle_state: Optional[str]
    memory_pressure_mb: Optional[int]
    packages: List[FaultResultStatePackagesItem]
    selinux: Optional[str]
    storage: Optional[FaultResultStateStorage]
    thermal_override: Optional[bool]
    thermal_status: Optional[str]


class FaultResultState(_FaultResultState, total=False):
    not_reproduced: List[str]
    profiles: List[FaultResultStateProfilesItem]


class FaultResultStatePackagesItem(TypedDict):
    bucket: Optional[str]
    bucket_before: Optional[str]
    bucket_set: bool
    disabled: Optional[bool]
    hibernated: Optional[bool]
    hidden: Optional[bool]
    inactive: Optional[bool]
    ops_before: List[FaultResultStatePackagesItemOpsBeforeItem]
    package: str
    revoked: List[str]


class FaultResultStatePackagesItemOpsBeforeItem(TypedDict):
    mode: str
    op: str
    uid: bool


class FaultResultStateProfilesItem(TypedDict):
    description: str
    evidence: str
    gaps: str
    id: str
    source: Optional[str]
    steps: List[str]


class FaultResultStateStorage(TypedDict):
    free_bytes: int
    total_bytes: int


class _FaultStateResult(TypedDict):
    active: List[str]
    always_finish_activities: Optional[bool]
    ballast_bytes: Optional[int]
    battery_saver: Optional[bool]
    data_readonly: Optional[bool]
    data_saver: Optional[bool]
    doze: Optional[bool]
    idle_state: Optional[str]
    memory_pressure_mb: Optional[int]
    packages: List[FaultStateResultPackagesItem]
    selinux: Optional[str]
    storage: Optional[FaultStateResultStorage]
    thermal_override: Optional[bool]
    thermal_status: Optional[str]


class FaultStateResult(_FaultStateResult, total=False):
    not_reproduced: List[str]
    profiles: List[FaultStateResultProfilesItem]


class FaultStateResultPackagesItem(TypedDict):
    bucket: Optional[str]
    bucket_before: Optional[str]
    bucket_set: bool
    disabled: Optional[bool]
    hibernated: Optional[bool]
    hidden: Optional[bool]
    inactive: Optional[bool]
    ops_before: List[FaultStateResultPackagesItemOpsBeforeItem]
    package: str
    revoked: List[str]


class FaultStateResultPackagesItemOpsBeforeItem(TypedDict):
    mode: str
    op: str
    uid: bool


class FaultStateResultProfilesItem(TypedDict):
    description: str
    evidence: str
    gaps: str
    id: str
    source: Optional[str]
    steps: List[str]


class FaultStateResultStorage(TypedDict):
    free_bytes: int
    total_bytes: int


class Finding(TypedDict):
    background: str
    foreground: str
    height: float
    kind: Literal["text", "large_text", "component"]
    ratio: float
    required: float
    width: float
    x: float
    y: float


class _Flow(TypedDict):
    bytes_down: int
    bytes_up: int
    host: str
    method: str
    millis: int
    outcome: str
    port: int
    proxy_id: int
    seq: int
    started: int
    started_ms: int


class Flow(_Flow, total=False):
    breakpoint: str
    bundle_id: str
    client_port: int
    content_type: str
    inspect: Literal["decrypted", "plain", "pinned", "passthrough"]
    inspect_note: str
    mocked: str
    path: str
    pid: int
    process: str
    protocol: str
    replay_of: int
    request_body: Body
    request_body_size: int
    request_headers: List[List[str]]
    response_body: Body
    response_body_size: int
    response_headers: List[List[str]]
    scheme: str
    status: int
    ttfb_ms: int
    url: str
    ws_dropped: int
    ws_frames: List[WsFrame]
    ws_next: int
    ws_open: bool


class _FocusNavigateResult(TypedDict):
    backend_used: Literal["native", "stock"]
    focused_element: Optional[Dict[str, Any]]
    path: List[FocusNavigateResultPathItem]
    selected: bool
    status: Literal["focused", "max_steps", "stuck"]
    steps: int
    success: bool


class FocusNavigateResult(_FocusNavigateResult, total=False):
    blocked_by: Literal["ime", "editable"]
    escapes: List[Literal["back", "tab"]]
    fallback_reason: str
    message: str


class _FocusNavigateResultPathItem(TypedDict):
    bounds: Bounds
    node: str
    window: int


class FocusNavigateResultPathItem(_FocusNavigateResultPathItem, total=False):
    content_desc: str
    descendant_label: str
    resource_id: str
    text: str


class FoldResult(TypedDict, total=False):
    angle: Optional[float]  # None or absent: no value
    angle_source: str
    band: Optional[str]  # None or absent: no value
    continuous: bool
    device_state: str
    display: str
    display_source: str
    duration: Optional[float]  # None or absent: no value
    folded: bool
    height: float
    held_s: int
    motion: str
    orientation: Optional[str]  # None or absent: no value
    posture: str
    postures: List[str]
    profile: Optional[str]  # None or absent: no value
    seconds: float
    springboard_posture: str
    target: float
    width: float


class _FoldStressResult(TypedDict):
    app: str
    checks: int
    cycles: int
    duration_ms: int
    hinge: float
    passed: bool
    screens: FoldStressResultScreens
    seed: int
    steps: int


class FoldStressResult(_FoldStressResult, total=False):
    again: FoldStressResultAgain
    canceled: bool
    failure: FoldStressResultFailure


class FoldStressResultAgain(TypedDict):
    bundle_id: str
    cycles: int
    seed: int


class FoldStressResultFailure(TypedDict):
    angle: float
    crash: Optional[Dict[str, Any]]
    cycle: int
    evidence: Dict[str, Any]
    finding: str
    id: Literal["not_running", "not_in_front", "wrong_screen", "no_window", "window_size", "other_screen", "outside"]
    kind: Literal["sweep", "stop", "reversal"]
    moves: List[FoldStressResultFailureMovesItem]
    screenshot: Optional[str]
    step: int


class FoldStressResultFailureMovesItem(TypedDict):
    ms: int
    rest: bool
    to: float


class FoldStressResultScreens(TypedDict):
    closed: Optional[FoldStressResultScreensClosed]
    open: FoldStressResultScreensOpen


class FoldStressResultScreensClosed(TypedDict):
    height: int
    width: int


class FoldStressResultScreensOpen(TypedDict):
    height: int
    width: int


class _ForegroundResult(TypedDict):
    activity: Optional[str]
    app_switcher: Optional[bool]
    backend_used: Literal["native", "stock"]
    bundle_id: Optional[str]
    keyguard_showing: Optional[bool]
    locked: Optional[bool]
    orientation: Optional[str]
    pid: Optional[int]
    rotation: Optional[float]
    screen_on: Optional[bool]
    secure: Optional[bool]
    task_id: Optional[int]
    user: Optional[int]


class ForegroundResult(_ForegroundResult, total=False):
    fallback_reason: str


class _FormFactorsResultItem(TypedDict):
    form_factor: str
    platform: str
    supported: bool


class FormFactorsResultItem(_FormFactorsResultItem, total=False):
    inputs: List[FormFactorsResultItemInputsItem]
    label: str
    profile: Profile
    reason: str
    sub_platform: Optional[str]  # None or absent: no value


class FormFactorsResultItemInputsItem(TypedDict):
    input: str
    label: str


class _Frame(TypedDict):
    address: str
    symbol: str


class Frame(_Frame, total=False):
    image: str
    source: str


class FrameStatsResult(TypedDict):
    age_ms: int
    deadline_missed: int
    device: str
    fps_moving: Optional[float]
    high_input_latency: int
    idle_gaps: int
    janky_frames: int
    janky_pct: Optional[float]
    missed_vsync: int
    moving_s: float
    p50_ms: Optional[float]
    p90_ms: Optional[float]
    p95_ms: Optional[float]
    p99_ms: Optional[float]
    package: str
    platform: str
    refresh_hz: Optional[float]
    reset: bool
    slow_bitmap_uploads: int
    slow_draw_commands: int
    slow_ui_thread: int
    source: str
    total_frames: int


class FramesResult(TypedDict):
    device: str
    fps: float
    frames: int
    idle: bool
    idle_s: float
    interval_p50_ms: Optional[float]
    interval_p95_ms: Optional[float]
    interval_p99_ms: Optional[float]
    jank: str
    long: int
    platform: str
    since_s: float
    source: str
    total: int
    vsync_hz: float
    window_s: float


class _GetpropResult(TypedDict):
    backend_used: Literal["native", "stock"]
    count: int
    properties: Dict[str, Optional[str]]


class GetpropResult(_GetpropResult, total=False):
    fallback_reason: str
    missing: List[str]


class _GlobalActionResult(TypedDict):
    accepted: bool
    action: str


class GlobalActionResult(_GlobalActionResult, total=False):
    showing: bool
    via: str
    warning: str


class _Golden(TypedDict):
    created_unix: int
    device_type: str
    name: str
    runtime: str
    runtime_build: str
    set: Optional[str]
    settled: bool
    stale_reason: Optional[str]
    udid: str
    valid: bool
    xcode: Optional[str]


class Golden(_Golden, total=False):
    profile: Optional[str]  # None or absent: no value
    unsettled: GoldenUnsettled


class _GoldenEnsureResult(TypedDict):
    built: bool
    golden: Golden


class GoldenEnsureResult(_GoldenEnsureResult, total=False):
    boot: Dict[str, Any]
    build_s: float
    replaced: GoldenEnsureResultReplaced
    settled_again: bool


class GoldenEnsureResultReplaced(TypedDict):
    runtime_build: str
    udid: str
    why: str


class GoldenUnsettled(TypedDict):
    busiest: List[Busy]
    cpu_pct: Optional[float]
    foreground_cpu_pct: Optional[float]
    settle_error: str


_GymCheckResult = TypedDict("_GymCheckResult", {
    "errors": "int",
    "failed": "int",
    "judged": "int",
    "params": "Dict[str, str]",
    "pass": "bool",
    "passed": "int",
    "results": "List[GymCheckResultResultsItem]",
    "score": "float",
    "task": "Optional[str]",
    "total": "int",
    "which": "Literal[\"success\", \"precondition\"]",
})


class GymCheckResult(_GymCheckResult, total=False):
    device: str
    platform: Literal["android", "ios"]
    reader_stopped: bool
    warning: str


class _GymCheckResultResultsItem(TypedDict):
    detail: str
    index: int
    kind: str
    passed: bool
    status: Literal["pass", "fail", "error", "judge"]


class GymCheckResultResultsItem(_GymCheckResultResultsItem, total=False):
    observed: Any
    via: Literal["root"]


class _HangWatchResult(TypedDict):
    bundle_id: Optional[str]
    pid: int
    watching: bool


class HangWatchResult(_HangWatchResult, total=False):
    events: List[HangWatchResultEventsItem]
    threshold_ms: int


class _HangWatchResultEventsItem(TypedDict):
    at_ms: int
    bundle_id: Optional[str]
    error: Optional[str]
    kind: str
    pid: int
    seq: int
    stack: Optional[str]
    threshold_ms: int


class HangWatchResultEventsItem(_HangWatchResultEventsItem, total=False):
    source: str
    stall_kind: str
    stalled_ms: int


class _HapticsResult(TypedDict):
    backend_used: Literal["native", "stock"]
    events: List[HapticsResultEventsItem]
    limits: List[str]
    recording: bool
    source: str


class HapticsResult(_HapticsResult, total=False):
    collapsed: int
    count: int
    fallback_reason: str
    since: str
    unparsed: int
    unparsed_lines: List[str]


class _HapticsResultEventsItem(TypedDict):
    amplitude: Optional[float]
    at_ms: int
    duration_ms: Optional[int]
    kind: Literal["oneshot", "waveform", "predefined", "composed", "other"]
    source: Literal["vibrator_service"]
    time: str


class HapticsResultEventsItem(_HapticsResultEventsItem, total=False):
    collapsed_before: int
    effect: str
    package: str
    pattern: List[HapticsResultEventsItemPatternItem]
    played_ms: int
    reason: str
    repeat: int
    status: str
    uid: int
    usage: str


class HapticsResultEventsItemPatternItem(TypedDict):
    amplitude: Optional[float]
    duration_ms: int


class HardwareKeyboardResult(TypedDict):
    backend_used: Literal["native", "stock"]
    on: bool


HelpResult2Item = TypedDict("HelpResult2Item", {
    "class": "str",
    "code": "str",
    "meaning": "str",
    "retryable": "bool",
    "same_device": "bool",
})


class _HelpResultItem(TypedDict):
    doc: str
    method: str
    platforms: List[str]


class HelpResultItem(_HelpResultItem, total=False):
    params: str
    physical: HelpResultItemPhysical


class _HelpResultItemPhysical(TypedDict):
    supported: bool


class HelpResultItemPhysical(_HelpResultItemPhysical, total=False):
    reason: str


class HighlightResult(TypedDict):
    backend_used: Literal["native"]
    count: int
    device: str
    expires_in_ms: int
    shapes: List[HighlightResultShapesItem]
    ttl_ms: int


class _HighlightResultShapesItem(TypedDict):
    bounds: HighlightResultShapesItemBounds
    type: Literal["rect", "circle", "hand_drawn_circle", "label"]


class HighlightResultShapesItem(_HighlightResultShapesItem, total=False):
    color: str
    seed: float
    stroke_width: float
    text: str


class _HighlightResultShapesItemBounds(TypedDict):
    height: float
    width: float
    x: float
    y: float


class HighlightResultShapesItemBounds(_HighlightResultShapesItemBounds, total=False):
    source_height: float
    source_width: float


class HitTestResult(TypedDict):
    hit: bool
    key: Optional[str]
    node: Optional[Dict[str, Any]]
    seq: int
    window: Optional[int]


class Hold(TypedDict):
    hold: str
    label: Optional[str]
    ttl_s: int
    until_unix_ms: Optional[int]


class HostAppPushResult(TypedDict, total=False):
    activity: str
    app: HostAppPushResultApp
    booted: bool
    bundle_id: str
    device: str
    devices: List[HostAppPushResultDevicesItem]
    dry_run: bool
    installed: bool
    launched: bool
    name: str
    platform: Literal["android", "ios"]


class HostAppPushResultApp(TypedDict):
    bundle_id: str
    platform: Literal["android", "ios"]
    version: Optional[str]


class _HostAppPushResultDevicesItem(TypedDict):
    device: str
    name: str
    state: str
    supported: bool


class HostAppPushResultDevicesItem(_HostAppPushResultDevicesItem, total=False):
    reason: str


class _HostAppResult(TypedDict):
    backend_used: Literal["native"]
    duration_ms: int
    exact: bool
    ok: bool
    output: str
    output_truncated: bool
    pid: int
    platform: Literal["android", "ios"]
    runtime: HostAppResultRuntime
    sandboxed: bool
    screen: HostAppResultScreen
    status: Literal["done", "step_failed", "crashed", "not_started", "refused", "timeout", "exit", "crash"]
    steps: List[HostAppResultStepsItem]
    stood_in: List[HostAppResultStoodInItem]
    timeout_s: int


class HostAppResult(_HostAppResult, total=False):
    activity: str
    bundle_id: str
    error: str
    network: bool
    package: str
    refused: HostAppResultRefused
    stack: str
    start_ms: int


class _HostAppResultRefused(TypedDict):
    kind: str
    name: str


_HostAppResultRefusedOptional = TypedDict("_HostAppResultRefusedOptional", {
    "from": "str",
}, total=False)


class HostAppResultRefused(_HostAppResultRefused, _HostAppResultRefusedOptional, total=False):
    pass


class _HostAppResultRuntime(TypedDict):
    release: str


class HostAppResultRuntime(_HostAppResultRuntime, total=False):
    api: int
    build: str


class _HostAppResultScreen(TypedDict):
    height: int
    width: int


class HostAppResultScreen(_HostAppResultScreen, total=False):
    dpi: int
    scale: float


class _HostAppResultStepsItem(TypedDict):
    ms: int
    ok: bool
    step: str
    texts: List[str]


class HostAppResultStepsItem(_HostAppResultStepsItem, total=False):
    activity: str
    elements: List[Dict[str, Any]]
    error: str
    home: bool
    screenshot: Dict[str, Any]
    settled: bool
    stood_in: List[HostAppResultStepsItemStoodInItem]
    x: float
    y: float


class _HostAppResultStepsItemStoodInItem(TypedDict):
    kind: Literal["service", "native", "library", "outside"]
    name: str


_HostAppResultStepsItemStoodInItemOptional = TypedDict("_HostAppResultStepsItemStoodInItemOptional", {
    "from": "str",
}, total=False)


class HostAppResultStepsItemStoodInItem(_HostAppResultStepsItemStoodInItem, _HostAppResultStepsItemStoodInItemOptional, total=False):
    harmless: str


class _HostAppResultStoodInItem(TypedDict):
    kind: Literal["service", "native", "library", "outside"]
    name: str


_HostAppResultStoodInItemOptional = TypedDict("_HostAppResultStoodInItemOptional", {
    "from": "str",
}, total=False)


class HostAppResultStoodInItem(_HostAppResultStoodInItem, _HostAppResultStoodInItemOptional, total=False):
    harmless: str


class _HostAppSetupResult(TypedDict):
    dry_run: bool
    items: List[Dict[str, Any]]
    platform: Literal["android", "ios"]
    ready: bool
    supported: bool


class HostAppSetupResult(_HostAppSetupResult, total=False):
    needs_confirmation: bool
    needs_license: bool
    next: str
    reason: str


class _HostResult(TypedDict):
    averages: List[HostResultAveragesItem]
    cpu_idle_pct: Optional[HostResultCpuIdlePct]
    hogs: List[HostResultHogsItem]
    load1: Optional[HostResultLoad1]
    load_trend: str
    reasons: List[str]
    snapshot: Dict[str, Any]
    thermal_state: Optional[str]
    thresholds: HostResultThresholds
    verdict: HostResultVerdict


class HostResult(_HostResult, total=False):
    history_note: str
    hogs_note: str
    hogs_unavailable: str


class HostResultAveragesItem(TypedDict):
    battery_samples: int
    free_percent: Optional[float]
    load1: Optional[float]
    samples: int
    thermal_samples: HostResultAveragesItemThermalSamples
    throttle_events: Optional[int]
    window_s: int
    worst_level: Literal["normal", "warning", "critical"]


class HostResultAveragesItemThermalSamples(TypedDict):
    critical: int
    fair: int
    nominal: int
    serious: int
    unknown: int


class HostResultCpuIdlePct(TypedDict):
    judged: float
    now: float


class _HostResultHogsItem(TypedDict):
    pid: int
    process: str
    respawns_per_min: float
    since: int


class HostResultHogsItem(_HostResultHogsItem, total=False):
    cpu_pct: float
    hint: str


class HostResultLoad1(TypedDict):
    judged: float
    now: float


class HostResultThresholds(TypedDict):
    backoff_free_gb: float
    max_load_per_cpu: float
    min_free_gb: float
    min_idle_pct: float


class HostResultVerdict(TypedDict):
    load_limit: Optional[float]
    reason: str
    reasons: List[str]
    verdict: Literal["admit", "hold", "backoff"]


class _HostTestResult(TypedDict):
    assumption_failures: int
    backend_used: Literal["native", "stock"]
    duration_ms: int
    ending: HostTestResultEnding
    errors: int
    failures: int
    ignored: int
    ok: int
    output: str
    output_truncated: bool
    passed: bool
    results: List[HostTestResultResultsItem]
    status: Literal["passed", "failed", "timeout", "exit", "crash", "no_tests"]
    summary: str
    tests: int
    timeout_s: int


class HostTestResult(_HostTestResult, total=False):
    bazel: HostTestResultBazel
    fallback_reason: str
    gradle: HostTestResultGradle
    jobs: int
    notes: List[str]
    pids: List[int]
    prepare_ms: int
    runtime: HostTestResultRuntime
    shards: int


class HostTestResultBazel(TypedDict):
    command: str
    target: str
    test_ms: Optional[int]


class _HostTestResultEnding(TypedDict):
    kind: Literal["completed", "timeout", "exit", "crash"]


class HostTestResultEnding(_HostTestResultEnding, total=False):
    during: HostTestResultEndingDuring
    exit_code: int
    signal: int
    timeout_s: int


HostTestResultEndingDuring = TypedDict("HostTestResultEndingDuring", {
    "class": "str",
    "test": "str",
})


class HostTestResultGradle(TypedDict):
    command: str
    reports: int
    task: str


_HostTestResultResultsItem = TypedDict("_HostTestResultResultsItem", {
    "class": "str",
    "code": "int",
    "current": "int",
    "duration_ms": "int",
    "status": "Literal[\"ok\", \"failure\", \"error\", \"ignored\", \"assumption_failure\"]",
    "test": "str",
})


class HostTestResultResultsItem(_HostTestResultResultsItem, total=False):
    stack: str


class HostTestResultRuntime(TypedDict):
    api: Optional[int]
    path: str
    profile: Literal["jvm", "framework"]
    release: str


class IdentityResult(TypedDict):
    app: str
    build: str
    directories: List[IdentityResultDirectoriesItem]
    env: str
    exe: Optional[str]
    state_dir: Optional[str]
    table_hash: str
    version: str


class IdentityResultDirectoriesItem(TypedDict):
    name: str
    path: Optional[str]
    set_by: str


class _ImeActionResult(TypedDict):
    action: Literal["go", "search", "send", "done", "next"]
    backend_used: Literal["native", "stock"]
    return_key: Optional[str]
    via: str


class ImeActionResult(_ImeActionResult, total=False):
    fallback_reason: str
    software_keyboard: Literal["brought up"]
    warning: str


class _ImeResult(TypedDict):
    action: Literal["list", "enable", "disable", "set", "current", "reset"]
    backend_used: Literal["native", "stock"]
    commands: List[str]
    current: Optional[str]
    enabled: List[str]


class ImeResult(_ImeResult, total=False):
    fallback_reason: str
    installed: List[str]
    previous: Optional[str]  # None or absent: no value


class _ImportResult(TypedDict):
    device: Device
    dropped: List[str]
    exported_as: str
    extracted: Dict[str, Any]
    relink_hints: List[LinkHint]


class ImportResult(_ImportResult, total=False):
    guest_identity: Dict[str, Any]
    mismatch: Optional[str]  # None or absent: no value
    note: str
    notes: List[str]
    resume: str
    runtime: ImportResultRuntime
    system_image: str


class ImportResultRuntime(TypedDict):
    build: str
    identifier: str
    name: str
    version: str


class IncreaseContrastResult(TypedDict):
    backend_used: Literal["native", "stock"]
    on: bool


class _InfoResult(TypedDict):
    device: Device


class InfoResult(_InfoResult, total=False):
    avd_dir: Optional[str]  # None or absent: no value
    data_path: str
    disk_full: List[InfoResultDiskFullItem]
    input: Optional[Dict[str, Any]]  # None or absent: no value
    profile: Optional[Profile]  # None or absent: no value
    running: Optional[Dict[str, Any]]  # None or absent: no value
    runtime_root: Optional[str]  # None or absent: no value
    system_image: Optional[str]  # None or absent: no value


class InfoResultDiskFullItem(TypedDict):
    disk: str
    image: str
    seconds: int
    writes: int


class _InspectCaResult(TypedDict):
    ca: Optional[InspectCaResultCa]
    devices: List[InspectCaResultDevicesItem]
    directory: str


class InspectCaResult(_InspectCaResult, total=False):
    note: str


class InspectCaResultCa(TypedDict):
    certificate: str
    expired: bool
    expires: str
    issuer: str
    label: str
    not_after: int
    not_before: int
    sha256: str
    subject: str


class InspectCaResultDevicesItem(TypedDict):
    ca_sha256: List[str]
    current: bool
    device: str
    inspecting: bool
    pid: int
    platform: str
    proxy_port: Optional[int]
    since_ms: int


class _IntegrityResult(TypedDict):
    seen_by: Literal["apps", "adb"]
    signals: List[IntegrityResultSignalsItem]


class IntegrityResult(_IntegrityResult, total=False):
    changed: List[str]
    note: str
    unchanged: List[str]


class IntegrityResultSignalsItem(TypedDict):
    active: bool
    changeable: bool
    description: str
    family: Literal["root", "emulator"]
    id: str


class _IntentResult(TypedDict):
    backend_used: Literal["native", "stock"]
    command: str
    kind: Literal["start", "broadcast", "service"]


class IntentResult(_IntentResult, total=False):
    activity: str
    chooser: bool
    dry_run: bool
    fallback_reason: str
    handlers: List[IntentResultHandlersItem]
    intent: str
    launch_state: str
    preferred: Optional[IntentResultPreferred]  # None or absent: no value
    resolved: Optional[IntentResultResolved]  # None or absent: no value
    result: int
    status: str
    total_time_ms: int
    warning: str


class _IntentResultHandlersItem(TypedDict):
    package: str


class IntentResultHandlersItem(_IntentResultHandlersItem, total=False):
    activity: str
    receiver: str
    service: str


class IntentResultPreferred(TypedDict):
    activity: str
    package: str


class IntentResultResolved(TypedDict):
    activity: str
    package: str


class _JobsResult(TypedDict):
    backend_used: Literal["native", "stock"]
    package: Optional[str]


class JobsResult(_JobsResult, total=False):
    count: int
    fallback_reason: str
    forced: bool
    job_id: int
    jobs: List[JobsResultJobsItem]
    namespace: str
    output: str
    ran: bool
    worker: JobsResultWorker
    workers: List[JobsResultWorkersItem]


class _JobsResultJobsItem(TypedDict):
    job_id: int
    package: str
    pending: bool
    periodic: bool
    required_constraints: List[str]
    running: bool
    service: str
    unsatisfied_constraints: List[str]
    user_id: int
    work_manager: bool


class JobsResultJobsItem(_JobsResultJobsItem, total=False):
    earliest_run_in_ms: int
    flex_ms: int
    interval_ms: int
    latest_run_in_ms: int
    namespace: str
    network_type: str
    worker_class: str


class _JobsResultWorker(TypedDict):
    state: str
    tags: List[str]
    work_id: str
    worker: str


class JobsResultWorker(_JobsResultWorker, total=False):
    job_id: int
    unique_name: str


class _JobsResultWorkersItem(TypedDict):
    state: str
    tags: List[str]
    work_id: str
    worker: str


class JobsResultWorkersItem(_JobsResultWorkersItem, total=False):
    job_id: int
    unique_name: str


class JournalResult(TypedDict):
    count: int
    device: str
    dirty: bool
    entries: List[JournalResultEntriesItem]
    holder: Optional[str]
    journaled: List[str]
    not_journaled: List[str]


class JournalResultEntriesItem(TypedDict):
    applied: Dict[str, Any]
    backend_used: Optional[str]
    key: str
    kind: str
    method: str
    owner: str
    prior: Dict[str, Any]
    seq: int
    state: str


class JournalRevertResult(TypedDict):
    device: str
    reverted: int
    steps: List[JournalRevertResultStepsItem]


class _JournalRevertResultStepsItem(TypedDict):
    backend_used: Optional[str]
    key: str
    kind: str
    outcome: Literal["reverted", "diverged", "revert_failed"]
    seq: int


class JournalRevertResultStepsItem(_JournalRevertResultStepsItem, total=False):
    error: str


class _KeyResult(TypedDict):
    backend_used: Literal["native", "stock"]
    keycodes: List[int]
    keys: List[str]
    long_press: bool


class KeyResult(_KeyResult, total=False):
    fallback_reason: str
    hold_ms: int


class _KeyboardLayoutResult(TypedDict):
    commands: List[str]
    hw: Optional[str]
    input_source: Optional[str]
    keyboards: List[str]
    known: List[str]
    layout: Optional[str]
    previous: List[str]
    switched_to: Optional[str]


class KeyboardLayoutResult(_KeyboardLayoutResult, total=False):
    restore_to: Dict[str, Optional[List[str]]]


class _KeyboardProfilesResult(TypedDict):
    active: Optional[str]
    backend_used: Literal["native"]
    profiles: List[KeyboardProfilesResultProfilesItem]


class KeyboardProfilesResult(_KeyboardProfilesResult, total=False):
    previous: Optional[str]  # None or absent: no value


class KeyboardProfilesResultProfilesItem(TypedDict):
    behavior: Dict[str, Any]
    evidence: str
    id: str
    name: str
    note: Optional[str]
    version: float


class _KeyboardResult(TypedDict):
    backend_used: Literal["native", "stock"]
    return_key: Optional[str]
    return_label: Optional[str]
    shown: bool
    type: Optional[str]
    window: Optional[int]


class KeyboardResult(_KeyboardResult, total=False):
    fallback_reason: str
    hidden: bool
    warning: str


class _KeychainItemsResult(TypedDict):
    backend_used: Literal["native", "stock"]
    bundle_id: str
    groups: List[str]


class KeychainItemsResult(_KeychainItemsResult, total=False):
    deleted: List[Dict[str, Any]]
    fallback_reason: str
    items: List[KeychainItemsResultItemsItem]
    note: str


_KeychainItemsResultItemsItem = TypedDict("_KeychainItemsResultItemsItem", {
    "accessible": "Optional[str]",
    "class": "str",
    "created": "Optional[str]",
    "group": "Optional[str]",
    "modified": "Optional[str]",
    "synchronizable": "bool",
})


class KeychainItemsResultItemsItem(_KeychainItemsResultItemsItem, total=False):
    account: str
    label: str
    port: int
    server: str
    service: str
    tag: str


class _KeystoreResult(TypedDict):
    backend_used: Literal["native", "stock"]


class KeystoreResult(_KeystoreResult, total=False):
    aliases: List[str]
    attestation: KeystoreResultAttestation
    bundle_id: str
    certificates: List[str]
    deleted: List[str]
    fallback_reason: str


class KeystoreResultAttestation(TypedDict):
    app: Optional[KeystoreResultAttestationApp]
    attestation_security_level: str
    attestation_version: int
    chain: List[KeystoreResultAttestationChainItem]
    challenge: str
    keymaster_security_level: str
    keymaster_version: int
    root_of_trust: Optional[KeystoreResultAttestationRootOfTrust]


class KeystoreResultAttestationApp(TypedDict):
    packages: List[KeystoreResultAttestationAppPackagesItem]
    signature_digests: List[str]


class KeystoreResultAttestationAppPackagesItem(TypedDict):
    name: str
    version: int


class KeystoreResultAttestationChainItem(TypedDict):
    issuer: str
    subject: str


class KeystoreResultAttestationRootOfTrust(TypedDict):
    device_locked: bool
    verified_boot_hash: Optional[str]
    verified_boot_key: str
    verified_boot_state: str


class _LaunchResult(TypedDict):
    pid: Optional[int]


class LaunchResult(_LaunchResult, total=False):
    activity: str
    backend_used: str
    fallback_reason: str


class _Lease(TypedDict):
    expires_in_s: int
    owner: str
    persist: bool


class Lease(_Lease, total=False):
    session: str


class _Link(TypedDict):
    active: Optional[bool]
    id: str
    kind: Literal["watch-phone", "car-phone", "headset-phone", "network"]
    mechanism: str
    members: List[LinkMembersItem]
    reason: str
    since: Optional[str]
    state: Literal["pending", "active", "broken"]


class Link(_Link, total=False):
    forwards: List[LinkForwardsItem]


class LinkForwardsItem(TypedDict):
    device: str
    host_port: Optional[int]
    port: int


class _LinkHint(TypedDict):
    kind: str
    peers: List[LinkHintPeersItem]
    role: str


class LinkHint(_LinkHint, total=False):
    mechanism: str


class _LinkHintPeersItem(TypedDict):
    name: str
    platform: str
    role: str


class LinkHintPeersItem(_LinkHintPeersItem, total=False):
    form_factor: str
    runtime: str


class LinkMembersItem(TypedDict):
    device: str
    name: Optional[str]
    platform: Literal["ios", "android"]
    role: str
    running: bool


class LinkResult(TypedDict):
    link: Link


class LinkStatusResult(TypedDict):
    checks: List[LinkStatusResultChecksItem]
    link: Link


class LinkStatusResultChecksItem(TypedDict):
    detail: str
    name: str
    ok: bool


class _LocaleResult(TypedDict):
    commands: List[str]
    note: str
    restarted: bool
    setting: str
    value: Optional[Union[List[str], str, bool]]


class LocaleResult(_LocaleResult, total=False):
    bundle_id: str
    restart_ms: int


class _LocationRouteResult(TypedDict):
    device: str
    platform: Literal["android", "ios"]
    state: Literal["playing", "paused", "finished", "stopped", "failed", "idle"]


class LocationRouteResult(_LocationRouteResult, total=False):
    distance_m: float
    duration_s: float
    elapsed_s: float
    error: str
    fix: LocationRouteResultFix
    interval_ms: int
    lap: int
    leg: int
    loop: bool
    points: int
    progress: float
    total_distance_m: float
    updates: int


class LocationRouteResultFix(TypedDict):
    altitude: Optional[float]
    bearing_deg: float
    latitude: float
    longitude: float
    speed_mps: float


class LogsResult(TypedDict):
    lines: List[str]
    stream_stopped: bool


class _LogsResult2(TypedDict):
    backend_used: str
    lines: List[str]


class LogsResult2(_LogsResult2, total=False):
    buffers: List[str]
    cleared: bool
    fallback_reason: str
    warning: str


class _LogsWatchResult(TypedDict):
    cursor: str
    lines: List[str]


class LogsWatchResult(_LogsWatchResult, total=False):
    missed: bool
    more: bool
    rebooted: bool


class LsResultItem(TypedDict):
    bytes: int
    dir: bool
    name: str


class _ManufacturerProfileResult(TypedDict):
    action: Literal["list", "describe", "apply", "reset"]


class ManufacturerProfileResult(_ManufacturerProfileResult, total=False):
    applied: Optional[str]  # None or absent: no value
    oem: str
    profile: Dict[str, Any]
    profiles: List[Dict[str, Any]]
    replaced: Optional[str]  # None or absent: no value
    status: Literal["applied", "partial"]
    steps: List[ManufacturerProfileResultStepsItem]


class _ManufacturerProfileResultStepsItem(TypedDict):
    facet: Literal["keyboard", "kill", "display"]
    status: Literal["applied", "failed"]


class ManufacturerProfileResultStepsItem(_ManufacturerProfileResultStepsItem, total=False):
    detail: str
    value: Optional[Union[str, Dict[str, Any]]]  # None or absent: no value


class _MediaSessionResult(TypedDict):
    backend_used: Literal["native", "stock"]
    media_button_session: Optional[Dict[str, Any]]
    sessions: List[MediaSessionResultSessionsItem]


class MediaSessionResult(_MediaSessionResult, total=False):
    fallback_reason: str
    handled_by: Optional[Dict[str, Any]]  # None or absent: no value
    key: str
    matched: bool
    previous_state: str
    restore: str
    state: str
    state_changed: bool
    waited_ms: int


class _MediaSessionResultSessionsItem(TypedDict):
    active: bool
    is_media_button_session: bool
    package: str
    state: str
    tag: str
    user_id: int


class MediaSessionResultSessionsItem(_MediaSessionResultSessionsItem, total=False):
    actions: List[str]
    metadata: Dict[str, Any]
    position_ms: int
    speed: float


class _MemAllocSitesResult(TypedDict):
    live_bytes: int
    note: str
    pid: int
    record_count: int
    site_count: int
    sites: List[MemAllocSitesResultSitesItem]
    total_bytes: int
    truncated: bool


class MemAllocSitesResult(_MemAllocSitesResult, total=False):
    identifier: str
    package: Optional[str]  # None or absent: no value
    path: str
    physical_footprint_bytes: Optional[int]  # None or absent: no value
    physical_footprint_peak_bytes: Optional[int]  # None or absent: no value
    process: str
    raw: str
    warnings: List[str]


class MemAllocSitesResultSitesItem(TypedDict):
    bytes: int
    count: int
    sizes: List[MemAllocSitesResultSitesItemSizesItem]
    stack: List[MemAllocSitesResultSitesItemStackItem]
    zygote_count: int


class MemAllocSitesResultSitesItemSizesItem(TypedDict):
    count: int
    size: int


class _MemAllocSitesResultSitesItemStackItem(TypedDict):
    address: str


class MemAllocSitesResultSitesItemStackItem(_MemAllocSitesResultSitesItemStackItem, total=False):
    image: str
    offset: str


class _MemArtifact(TypedDict):
    app: Optional[str]
    bytes: int
    device: str
    file: str
    format: str
    id: str
    kind: Literal["hprof", "memgraph", "mem_report"]
    path: str
    platform: Literal["ios", "android"]
    time: int
    tool: str


class MemArtifact(_MemArtifact, total=False):
    evicted: List[str]
    summary: Any


class MemArtifactDeleteResult(TypedDict):
    bytes: int
    deleted: str


class _MemArtifactResult(TypedDict):
    app: Optional[str]
    bytes: int
    device: str
    file: str
    format: str
    id: str
    kind: Literal["hprof", "memgraph", "mem_report"]
    path: str
    platform: Literal["ios", "android"]
    time: int
    tool: str


class MemArtifactResult(_MemArtifactResult, total=False):
    base64: str
    evicted: List[str]
    note: str
    size: int
    summary: Any
    text: str
    truncated: bool


class MemArtifactsResult(TypedDict):
    artifacts: List[MemArtifact]
    budget_bytes: int
    total_bytes: int


class _MemHeapResult(TypedDict):
    classes: List[Dict[str, Any]]
    pid: int


class MemHeapResult(_MemHeapResult, total=False):
    bytes: Optional[int]  # None or absent: no value
    class_count: int
    heaps: List[MemHeapResultHeapsItem]
    identifier: str
    nodes: Optional[int]  # None or absent: no value
    note: str
    package: Optional[str]  # None or absent: no value
    path: str
    physical_footprint_bytes: Optional[int]  # None or absent: no value
    physical_footprint_peak_bytes: Optional[int]  # None or absent: no value
    process: str
    raw: str
    record: Record
    retained: Dict[str, Any]
    retained_error: str
    warnings: List[str]
    zones: Optional[int]  # None or absent: no value


class MemHeapResultHeapsItem(TypedDict):
    bytes: int
    heap: str
    nodes: int


class _MemHistoryResult(TypedDict):
    address: str
    events: List[MemHistoryResultEventsItem]
    pid: int


class MemHistoryResult(_MemHistoryResult, total=False):
    identifier: str
    package: Optional[str]  # None or absent: no value
    path: str
    physical_footprint_bytes: Optional[int]  # None or absent: no value
    physical_footprint_peak_bytes: Optional[int]  # None or absent: no value
    process: str
    raw: str
    warnings: List[str]


class MemHistoryResultEventsItem(TypedDict):
    end: str
    event: str
    size: Optional[int]
    stack: List[Frame]
    start: str


class _MemLeaksResult(TypedDict):
    leak_count: int
    leaks: List[Dict[str, Any]]
    pid: int
    stacks: bool


class MemLeaksResult(_MemLeaksResult, total=False):
    abi: str
    identifier: str
    leaked_bytes: Optional[int]  # None or absent: no value
    listed_count: int
    malloced_bytes: Optional[int]  # None or absent: no value
    nodes: Optional[int]  # None or absent: no value
    note: str
    package: Optional[str]  # None or absent: no value
    path: str
    physical_footprint_bytes: Optional[int]  # None or absent: no value
    physical_footprint_peak_bytes: Optional[int]  # None or absent: no value
    process: str
    raw: str
    truncated: bool
    warnings: List[str]


class _MemMeminfoResult(TypedDict):
    categories: List[Dict[str, Any]]
    objects: Dict[str, int]
    pid: int
    total: Dict[str, Any]
    total_pss_bytes: int


class MemMeminfoResult(_MemMeminfoResult, total=False):
    dalvik_details: List[Dict[str, Any]]
    identifier: str
    package: Optional[str]  # None or absent: no value
    path: str
    physical_footprint_bytes: Optional[int]  # None or absent: no value
    physical_footprint_peak_bytes: Optional[int]  # None or absent: no value
    process: str
    raw: str
    warnings: List[str]


class _MemVmmapResult(TypedDict):
    pid: int
    regions: List[Dict[str, Any]]
    total: Optional[Dict[str, Any]]


class MemVmmapResult(_MemVmmapResult, total=False):
    identifier: str
    malloc_total: Optional[Dict[str, Any]]  # None or absent: no value
    malloc_zones: List[Dict[str, Any]]
    package: Optional[str]  # None or absent: no value
    path: str
    physical_footprint_bytes: Optional[int]  # None or absent: no value
    physical_footprint_peak_bytes: Optional[int]  # None or absent: no value
    process: str
    raw: str
    readonly_libraries: Dict[str, Any]
    rollup: Dict[str, Any]
    warnings: List[str]
    writable_regions: Dict[str, Any]


class MemoryResult(TypedDict):
    balloon: Literal["none", "waiting", "no_driver", "active"]
    balloon_bytes: int
    guest: MemoryResultGuest
    guest_ram_resident_bytes: Optional[int]
    host_rss_bytes: Optional[int]
    released_bytes: int
    reported_bytes: int
    reporting: bool
    target_bytes: int


class MemoryResultGuest(TypedDict):
    available_bytes: Optional[int]
    caches_bytes: Optional[int]
    free_bytes: Optional[int]
    total_bytes: Optional[int]


class _MemorySampleResult(TypedDict):
    available: bool
    devices: List[MemorySampleResultDevicesItem]
    host_bytes: int


class MemorySampleResult(_MemorySampleResult, total=False):
    reason: str


class MemorySampleResultDevicesItem(TypedDict):
    footprint_bytes: int
    processes: int
    udid: str


class _MemoryWarningResult(TypedDict):
    backend_used: Literal["native"]
    scope: Literal["device"]


class MemoryWarningResult(_MemoryWarningResult, total=False):
    note: str


class MethodTraceResult(TypedDict):
    app: str
    calls: int
    composable_calls: int
    composables: List[TraceNode]
    composables_truncated: int
    duration_ms: int
    exact: bool
    framework: str
    limits: List[str]
    methods: List[TraceNode]
    methods_truncated: int
    pid: int
    platform: str
    records: int
    source: str
    threads: List[MethodTraceResultThreadsItem]
    trace_bytes: int


class MethodTraceResultThreadsItem(TypedDict):
    calls: int
    id: int
    name: str


class _MicSourceResult(TypedDict):
    bundle_id: Optional[str]
    delay_ms: Optional[int]
    duration_ms: Optional[int]
    gain: Optional[float]
    hz: Optional[float]
    loop: Optional[bool]
    note: str
    path: Optional[str]
    source: Literal["off", "silence", "tone", "file"]


class MicSourceResult(_MicSourceResult, total=False):
    heard_ms: int
    state: Literal["off", "waiting", "playing", "ended"]


class MotionTraceResult(TypedDict):
    duration_ms: int
    interval_ms: int
    samples: List[MotionTraceResultSamplesItem]
    sensors: List[str]


class MotionTraceResult2(TypedDict):
    duration_ms: int
    restored: bool
    samples: int
    sensors: List[str]


class MotionTraceResultSamplesItem(TypedDict):
    sensor: str
    t_ms: int
    values: List[float]


class _MultiTouchResult(TypedDict):
    finger_spacing: float
    fingers: int


class MultiTouchResult(_MultiTouchResult, total=False):
    system_alerts: Dict[str, Any]
    warning: str


class NavGraphResult(TypedDict):
    app: str
    current: Optional[str]
    recording: bool
    screens: List[NavGraphResultScreensItem]
    start: Optional[str]
    transitions: List[NavGraphResultTransitionsItem]


class NavGraphResultScreensItem(TypedDict):
    activity: Optional[str]
    first_seen_ms: int
    id: str
    last_seen_ms: int
    source: str
    visits: int


NavGraphResultTransitionsItem = TypedDict("NavGraphResultTransitionsItem", {
    "count": "int",
    "failures": "int",
    "from": "str",
    "id": "int",
    "last_seen_ms": "int",
    "method": "str",
    "params": "Dict[str, Any]",
    "replayable": "bool",
    "to": "str",
})


class _NavigateToResult(TypedDict):
    current: Optional[str]
    duration_ms: int
    path: List[str]
    reached: bool
    screen: str
    steps: int


class NavigateToResult(_NavigateToResult, total=False):
    error: str


class _NetFail(TypedDict):
    ended: bool
    hits: int
    kind: Literal["refused", "dns"]


class NetFail(_NetFail, total=False):
    duration_s: float
    host: str
    limit: int


class _NetworkBreakpointsResult(TypedDict):
    inspecting: bool
    rules: int


class NetworkBreakpointsResult(_NetworkBreakpointsResult, total=False):
    note: str


class NetworkClearResult(TypedDict):
    boot_injected: bool
    injected: bool
    reboot_required: bool


class _NetworkFlowsResult(TypedDict):
    dropped: int
    first_seq: int
    flows: List[Flow]
    next_seq: int


class NetworkFlowsResult(_NetworkFlowsResult, total=False):
    note: str
    seq_status: Literal["dropped", "not_yet"]


class _NetworkHarResult(TypedDict):
    bodies: bool
    bodies_dropped: int
    bodies_truncated: int
    bytes: int
    entries: int
    flows_dropped: int
    headers_dropped: int
    path: str
    reveal: bool
    tunnels_skipped: int


class NetworkHarResult(_NetworkHarResult, total=False):
    note: str


class _NetworkInspectResult(TypedDict):
    inspecting: bool


class NetworkInspectResult(_NetworkInspectResult, total=False):
    body_limit: int
    ca: NetworkInspectResultCa
    ca_removed: bool
    guest_proxy: str
    note: str
    proxy_cleared: bool
    proxy_port: int
    recovered: bool
    trust: str
    trust_note: str
    was_inspecting: bool


class NetworkInspectResultCa(TypedDict):
    certificate: str
    label: str
    not_after: int
    sha256: str
    subject: str


class _NetworkMockResult(TypedDict):
    file: Optional[str]
    inspecting: bool
    rules: int


class NetworkMockResult(_NetworkMockResult, total=False):
    note: str


class NetworkMocksResult(TypedDict):
    error: Optional[str]
    file: Optional[str]
    hits: List[NetworkMocksResultHitsItem]
    inspecting: bool
    rules: List[Dict[str, Any]]


class NetworkMocksResultHitsItem(TypedDict):
    ended: bool
    hits: int
    id: str


class NetworkPausedResult(TypedDict):
    breakpoints: List[Dict[str, Any]]
    inspecting: bool
    paused: List[NetworkPausedResultPausedItem]


class _NetworkPausedResultPausedItem(TypedDict):
    breakpoint: str
    held_ms: int
    host: str
    id: str
    method: str
    path: str
    remaining_ms: int
    request_headers: List[List[str]]
    stage: Literal["request", "response"]
    started_ms: int
    timeout_ms: int


class NetworkPausedResultPausedItem(_NetworkPausedResultPausedItem, total=False):
    response_headers: List[List[str]]
    status: int


class NetworkReleaseResult(TypedDict):
    breakpoint: str
    edited: bool
    held_ms: int
    released: str
    stage: Literal["request", "response"]


class NetworkReplayResult(TypedDict):
    content_type: Optional[str]
    error: Optional[str]
    flow: int
    method: str
    millis: int
    new_flow: Optional[int]
    outcome: str
    protocol: str
    request_body_size: int
    response_body: Optional[Body]
    response_body_size: Optional[int]
    response_headers: List[List[str]]
    status: Optional[int]
    status_text: Optional[str]
    trailers_dropped: int
    ttfb_ms: Optional[int]
    url: str


class _NetworkShapeResult(TypedDict):
    inject_mode: Literal["none", "launchd", "boot"]
    injected: bool
    profile: Shape
    proxy_port: Optional[int]


class NetworkShapeResult(_NetworkShapeResult, total=False):
    boot_injected: bool
    commands: List[str]
    dns_flushed: bool
    fail: NetFail
    profile_path: str
    reboot_required: bool
    warnings: List[str]


class _NetworkStateResult(TypedDict):
    boot_injected: bool
    injected: bool
    profile: Shape
    proxy_port: Optional[int]


class NetworkStateResult(_NetworkStateResult, total=False):
    fail: NetFail
    inspected_by: int
    inspecting: bool
    network_status: List[str]
    pinned: List[str]
    stale: NetworkStateResultStale
    trust_note: str


class _NetworkStateResultStale(TypedDict):
    note: str


class NetworkStateResultStale(_NetworkStateResultStale, total=False):
    ca_sha256: List[str]
    guest_proxy: Optional[str]  # None or absent: no value
    pid: int
    proxy_port: Optional[int]  # None or absent: no value
    since_ms: int
    trusted: bool


class NetworkStatsResult(TypedDict):
    avg_ms: Optional[int]
    bytes_down: int
    bytes_up: int
    dropped: int
    error_rate: float
    errors: int
    hosts: List[NetworkStatsResultHostsItem]
    next_seq: int
    p50_ms: Optional[int]
    p95_ms: Optional[int]
    requests: int


class NetworkStatsResultHostsItem(TypedDict):
    avg_ms: Optional[int]
    bytes_down: int
    bytes_up: int
    endpoints: List[NetworkStatsResultHostsItemEndpointsItem]
    error_rate: float
    errors: int
    host: str
    p50_ms: Optional[int]
    p95_ms: Optional[int]
    port: int
    requests: int
    scheme: Optional[str]


class NetworkStatsResultHostsItemEndpointsItem(TypedDict):
    avg_ms: Optional[int]
    bytes_down: int
    bytes_up: int
    error_rate: float
    errors: int
    method: str
    p50_ms: Optional[int]
    p95_ms: Optional[int]
    path: Optional[str]
    requests: int


class _NotificationPolicyResult(TypedDict):
    backend_used: Literal["native", "stock"]
    changes: List[NotificationPolicyResultChangesItem]
    dnd_access: List[str]
    listeners: List[str]


class NotificationPolicyResult(_NotificationPolicyResult, total=False):
    bundle_id: str
    channels: Optional[List[NotificationPolicyResultChannelsItem]]  # None or absent: no value
    channels_error: str
    fallback_reason: str
    importance: Optional[str]  # None or absent: no value
    notifications_enabled: Optional[bool]  # None or absent: no value
    notifications_error: str


class NotificationPolicyResultChangesItem(TypedDict, total=False):
    allowed: bool
    bundle_id: str
    dnd_access: bool
    listener: str
    notifications_enabled: bool


class NotificationPolicyResultChannelsItem(TypedDict):
    id: str
    importance: Optional[int]
    name: Optional[str]


class _NotificationPostResult(TypedDict):
    backend_used: Literal["native", "stock"]
    notification: NotificationPostResultNotification
    tag: str


class NotificationPostResult(_NotificationPostResult, total=False):
    fallback_reason: str


class _NotificationPostResult2(TypedDict):
    backend_used: Literal["native", "stock"]
    bundle_id: str
    note: str
    via: Literal["push"]


class NotificationPostResult2(_NotificationPostResult2, total=False):
    fallback_reason: str


class NotificationPostResultNotification(TypedDict):
    actions: List[str]
    big_text: Optional[str]
    bundle_id: str
    channel: Optional[str]
    clearable: bool
    conversation_title: Optional[str]
    entries: List[NotificationPostResultNotificationEntriesItem]
    group_summary: bool
    id: int
    importance: Optional[int]
    key: str
    lines: List[str]
    ongoing: bool
    picture: bool
    posted_ms: Optional[int]
    sub_text: Optional[str]
    tag: Optional[str]
    text: Optional[str]
    title: Optional[str]
    updated_ms: Optional[int]


class NotificationPostResultNotificationEntriesItem(TypedDict):
    sender: Optional[str]
    text: Optional[str]


class _NotificationResult(TypedDict):
    action: Literal["find", "wait", "tap", "dismiss", "reply", "clear_all"]
    waited_ms: int


class NotificationResult(_NotificationResult, total=False):
    absent: bool
    backend_used: Literal["native", "stock"]
    button: str
    cleared: List[Dict[str, Any]]
    cursor: str
    fallback_reason: str
    kept: int
    locked: bool
    notification: Dict[str, Any]
    source: Literal["store", "screen"]
    warning: str


class _NotificationsResult(TypedDict):
    backend_used: Literal["native", "stock"]
    count: int
    notifications: List[NotificationsResultNotificationsItem]


class NotificationsResult(_NotificationsResult, total=False):
    fallback_reason: str


class NotificationsResult2(TypedDict):
    backend_used: Literal["native"]
    count: int
    notifications: List[NotificationsResult2NotificationsItem]
    source: Literal["store"]


class NotificationsResult2NotificationsItem(TypedDict):
    app: Optional[str]
    bundle_id: str
    identifier: str
    key: str
    posted_ms: int
    subtitle: Optional[str]
    text: Optional[str]
    thread: Optional[str]
    title: Optional[str]
    updated_ms: int


class _NotificationsResult3(TypedDict):
    count: int
    notifications: List[NotificationsResult3NotificationsItem]
    source: Literal["screen"]


class NotificationsResult3(_NotificationsResult3, total=False):
    backend_used: Literal["native"]
    fallback_reason: str
    warning: str


class NotificationsResult3NotificationsItem(TypedDict):
    app: Optional[str]
    stacked: bool
    text: Optional[str]
    time: Optional[str]
    title: Optional[str]


class NotificationsResultNotificationsItem(TypedDict):
    actions: List[str]
    big_text: Optional[str]
    bundle_id: str
    channel: Optional[str]
    clearable: bool
    conversation_title: Optional[str]
    entries: List[NotificationsResultNotificationsItemEntriesItem]
    group_summary: bool
    id: int
    importance: Optional[int]
    key: str
    lines: List[str]
    ongoing: bool
    picture: bool
    posted_ms: Optional[int]
    sub_text: Optional[str]
    tag: Optional[str]
    text: Optional[str]
    title: Optional[str]
    updated_ms: Optional[int]


class NotificationsResultNotificationsItemEntriesItem(TypedDict):
    sender: Optional[str]
    text: Optional[str]


class _NotificationsWatchResult(TypedDict):
    added: List[NotificationsWatchResultAddedItem]
    backend_used: Literal["native", "stock"]
    cursor: str
    removed: List[NotificationsWatchResultRemovedItem]


class NotificationsWatchResult(_NotificationsWatchResult, total=False):
    fallback_reason: str


class NotificationsWatchResult2(TypedDict):
    added: List[NotificationsWatchResult2AddedItem]
    backend_used: Literal["native"]
    cursor: str
    removed: List[NotificationsWatchResult2RemovedItem]
    source: Literal["store"]


class NotificationsWatchResult2AddedItem(TypedDict):
    again: bool
    app: Optional[str]
    bundle_id: str
    identifier: str
    key: str
    posted_ms: int
    subtitle: Optional[str]
    text: Optional[str]
    thread: Optional[str]
    title: Optional[str]
    updated_ms: int


class NotificationsWatchResult2RemovedItem(TypedDict):
    bundle_id: Optional[str]
    key: str


class NotificationsWatchResultAddedItem(TypedDict):
    actions: List[str]
    again: bool
    big_text: Optional[str]
    bundle_id: str
    channel: Optional[str]
    clearable: bool
    conversation_title: Optional[str]
    entries: List[NotificationsWatchResultAddedItemEntriesItem]
    group_summary: bool
    id: int
    importance: Optional[int]
    key: str
    lines: List[str]
    ongoing: bool
    picture: bool
    posted_ms: Optional[int]
    sub_text: Optional[str]
    tag: Optional[str]
    text: Optional[str]
    title: Optional[str]
    updated_ms: Optional[int]


class NotificationsWatchResultAddedItemEntriesItem(TypedDict):
    sender: Optional[str]
    text: Optional[str]


class NotificationsWatchResultRemovedItem(TypedDict):
    bundle_id: Optional[str]
    key: str


class NotifyResult(TypedDict):
    backend_used: Literal["native"]
    name: str
    state: Optional[float]


class _ObserveResult(TypedDict):
    backend_used: Literal["native", "stock"]
    captured_ns: int
    device: str
    device_uptime_ms: int
    displays: List[Dict[str, Any]]
    epoch: str
    focus: Optional[ObserveResultFocus]
    frame: str
    platform: str
    read_ms: int
    seq: int
    source: str
    windows: List[ObserveResultWindowsItem]
    wire: int


class ObserveResult(_ObserveResult, total=False):
    a11y_focus: Optional[ObserveResultA11yFocus]  # None or absent: no value
    automation: bool
    covered: List[ObserveResultCoveredItem]
    covered_omitted: int
    errors: List[ObserveResultErrorsItem]
    foreground_activity: Optional[str]  # None or absent: no value
    hidden_regions: List[ObserveResultHiddenRegionsItem]
    incomplete: str
    keyboard: Dict[str, Any]
    other_displays: List[Dict[str, Any]]
    primary_window: Optional[ObserveResultPrimaryWindow]  # None or absent: no value
    scope: ObserveResultScope
    screen_identity: Optional[ObserveResultScreenIdentity]  # None or absent: no value
    screenshot: ObserveResultScreenshot
    sources: List[str]
    suggestions: List[ObserveResultSuggestionsItem]
    supplement: ObserveResultSupplement
    truncation: List[str]
    view: ObserveResultView
    window_state: ObserveResultWindowState


class ObserveResultA11yFocus(TypedDict):
    node: str
    window: int


class _ObserveResultCoveredItem(TypedDict):
    bounds: Bounds
    by: ObserveResultCoveredItemBy
    label: str
    node: str
    nodes: List[Dict[str, Any]]
    window: int


class ObserveResultCoveredItem(_ObserveResultCoveredItem, total=False):
    nodes_omitted: int


class ObserveResultCoveredItemBy(TypedDict):
    label: str
    node: str
    window: int


class ObserveResultErrorsItem(TypedDict):
    app: Optional[str]
    error: str
    pid: Optional[int]


class ObserveResultFocus(TypedDict):
    node: str
    window: int


class ObserveResultHiddenRegionsItem(TypedDict):
    area_percent: float
    bounds: Bounds
    reason: str
    window: int


class ObserveResultPrimaryWindow(TypedDict):
    app: Optional[str]
    window: int


class _ObserveResultScope(TypedDict):
    applied: List[str]
    nodes_after: int
    nodes_before: int


class ObserveResultScope(_ObserveResultScope, total=False):
    app: str
    region: Dict[str, Any]


class ObserveResultScreenIdentity(TypedDict):
    components: ObserveResultScreenIdentityComponents
    confidence: Literal["high", "medium", "low"]
    key: str
    platform: Literal["android", "ios"]
    source: Literal["heuristic", "sdk"]


class ObserveResultScreenIdentityComponents(TypedDict, total=False):
    bundle_id: str
    focused_element_id: str
    keyboard_visible: bool
    modal_class: str
    modal_title: str
    navigation_route: str
    navigation_title: str
    presentation: str
    selected_tab: str


class _ObserveResultScreenshot(TypedDict):
    captured_ns: int
    height: float
    seq: int
    skew_ms: Optional[int]
    width: float


class ObserveResultScreenshot(_ObserveResultScreenshot, total=False):
    backend_used: str
    fallback_reason: str
    png: str


class ObserveResultSuggestionsItem(TypedDict):
    confidence: float
    key: str
    label: Optional[str]
    method: Literal["tap", "swipe"]
    params: Dict[str, Any]
    type: Literal["input", "toggle", "scroll", "navigation", "action"]
    window: int


class _ObserveResultSupplement(TypedDict):
    merged: bool


class ObserveResultSupplement(_ObserveResultSupplement, total=False):
    nodes: int
    package: str
    reason: str
    source: str
    why: str
    window: int


class ObserveResultView(TypedDict):
    api: Optional[int]
    display: int
    name: Literal["automobile", "raw"]


ObserveResultWindowState = TypedDict("ObserveResultWindowState", {
    "class": "Optional[str]",
    "package": "Optional[str]",
})


class _ObserveResultWindowsItem(TypedDict):
    active: bool
    bounds: Bounds
    display: int
    focused: bool
    hash: str
    id: int
    kind: str
    layer: int
    root: Optional[Dict[str, Any]]


class ObserveResultWindowsItem(_ObserveResultWindowsItem, total=False):
    app: Optional[str]  # None or absent: no value
    incomplete: str


class ObserveStopResult(TypedDict):
    stopped: bool
    watch_ended: bool


class Pacing(TypedDict, total=False):
    canceled: bool
    steps: List[Dict[str, Any]]
    timed_out: bool
    waited_s: float


class _ParkResult(TypedDict):
    device: str
    stop_ms: float


class ParkResult(_ParkResult, total=False):
    errors: List[str]
    frozen: bool
    gone: int
    note: str
    passes: int
    procs: int
    settle_check_s: float
    stopped: int


class _Parked(TypedDict):
    device: str
    stop_ms: float


class Parked(_Parked, total=False):
    errors: List[str]
    frozen: bool
    gone: int
    note: str
    passes: int
    procs: int
    stopped: int


_PerfBaselineResult = TypedDict("_PerfBaselineResult", {
    "created": "int",
    "device": "str",
    "expired": "bool",
    "expires": "int",
    "from": "int",
    "host_load": "Optional[float]",
    "metrics": "Dict[str, PerfBaselineResultMetricsValue]",
    "name": "str",
    "runs": "int",
    "to": "int",
    "updated": "int",
    "weight": "float",
})


class PerfBaselineResult(_PerfBaselineResult, total=False):
    app: str
    merged: bool
    notes: List[str]
    replaced: bool


class _PerfBaselineResultMetricsValue(TypedDict):
    samples: int
    spread: Dict[str, float]
    stats: Dict[str, float]


class PerfBaselineResultMetricsValue(_PerfBaselineResultMetricsValue, total=False):
    exact: bool
    unit: str


class PerfBaselinesResult(TypedDict):
    baselines: List[PerfBaselinesResultBaselinesItem]


class PerfBaselinesResult2(TypedDict):
    device: str
    metrics: Dict[str, Any]
    name: str


PerfBaselinesResultBaselinesItem = TypedDict("PerfBaselinesResultBaselinesItem", {
    "app": "Optional[str]",
    "created": "int",
    "device": "str",
    "expired": "bool",
    "expires": "int",
    "from": "int",
    "metrics": "List[str]",
    "name": "str",
    "runs": "int",
    "to": "int",
    "updated": "int",
})


_PerfCheckResult = TypedDict("_PerfCheckResult", {
    "app": "Optional[str]",
    "baseline": "Optional[Dict[str, Any]]",
    "counts": "PerfCheckResultCounts",
    "device": "str",
    "fail_on": "Literal[\"error\", \"warning\", \"never\"]",
    "form_factor": "Optional[str]",
    "from": "int",
    "host_load": "Optional[float]",
    "host_load_source": "Literal[\"window\", \"now\"]",
    "host_loaded": "bool",
    "max_host_load": "float",
    "notes": "List[str]",
    "passed": "bool",
    "platform": "Literal[\"ios\", \"android\"]",
    "record": "Optional[Dict[str, Any]]",
    "results": "List[PerfCheckResultResultsItem]",
    "to": "int",
    "verdict": "Literal[\"pass\", \"fail\", \"not_evaluated\"]",
})


class PerfCheckResult(_PerfCheckResult, total=False):
    record_error: str


PerfCheckResultCounts = TypedDict("PerfCheckResultCounts", {
    "fail": "int",
    "not_evaluated": "int",
    "pass": "int",
    "warn": "int",
})


class PerfCheckResultResultsItem(TypedDict):
    baseline: Optional[float]
    delta: Optional[float]
    delta_pct: Optional[float]
    exact: bool
    limit: Optional[float]
    metric: str
    noise: Optional[float]
    op: Literal["<=", "<", ">=", ">"]
    reason: Optional[str]
    rule: str
    samples: int
    score: Optional[float]
    severity: Literal["warning", "error"]
    stat: str
    unit: Optional[str]
    value: Optional[float]
    verdict: Literal["pass", "warn", "fail", "not_evaluated"]


class _PerfMetricsResult(TypedDict):
    devices: List[PerfMetricsResultDevicesItem]
    retention: PerfRetention
    root: str


class PerfMetricsResult(_PerfMetricsResult, total=False):
    note: str


class PerfMetricsResultDevicesItem(TypedDict):
    device: str
    metrics: List[PerfMetricsResultDevicesItemMetricsItem]
    records: int


class PerfMetricsResultDevicesItemMetricsItem(TypedDict):
    metric: str
    tiers: List[PerfMetricsResultDevicesItemMetricsItemTiersItem]
    unit: Optional[str]


PerfMetricsResultDevicesItemMetricsItemTiersItem = TypedDict("PerfMetricsResultDevicesItemMetricsItemTiersItem", {
    "from": "int",
    "points": "int",
    "tier": "Literal[\"raw\", \"mid\", \"long\"]",
    "to": "int",
})


class _PerfRecord(TypedDict):
    bytes: int
    device: str
    format: str
    id: str
    kind: str
    path: str
    platform: Literal["ios", "android"]
    t0: int
    t1: int
    tool: str


class PerfRecord(_PerfRecord, total=False):
    app: Optional[str]  # None or absent: no value
    artifact: str
    dir: str
    open_with: Optional[str]  # None or absent: no value
    summary: Any
    tool_version: Optional[str]  # None or absent: no value


class _PerfRecordCompareResult(TypedDict):
    a: Dict[str, Any]
    b: Dict[str, Any]
    changes: List[PerfRecordCompareResultChangesItem]
    device: str
    id: str
    omitted: int
    other: str
    query: Literal["compare"]


class PerfRecordCompareResult(_PerfRecordCompareResult, total=False):
    truncated: Dict[str, Any]


class _PerfRecordCompareResultChangesItem(TypedDict):
    a_pct: float
    b_pct: float
    delta_pct: float
    function: str


class PerfRecordCompareResultChangesItem(_PerfRecordCompareResultChangesItem, total=False):
    a_ms: float
    b_ms: float


class PerfRecordDeleteResult(TypedDict):
    bytes: int
    deleted: str


class PerfRecordOpenResult(TypedDict):
    artifact: str
    commands: List[List[str]]
    id: str
    note: Optional[str]
    open_with: Optional[str]


class _PerfRecordQueryResult(TypedDict):
    device: str
    id: str
    query: Literal["top", "tree", "hangs", "window", "frames"]


class PerfRecordQueryResult(_PerfRecordQueryResult, total=False):
    basis: str
    frame_timeline: Dict[str, Any]
    frames: int
    functions: List[PerfRecordQueryResultFunctionsItem]
    gc: Dict[str, Any]
    hangs: Any
    late: int
    late_reasons: List[PerfRecordQueryResultLateReasonsItem]
    omitted: int
    roots: List[Dict[str, Any]]
    samples: int
    source: Literal["perfetto", "xctrace"]
    top: List[Dict[str, Any]]
    total_weight: int
    truncated: PerfRecordQueryResultTruncated
    unavailable: str
    unit: Literal["samples", "nanos"]
    worst: List[Dict[str, Any]]


class _PerfRecordQueryResultFunctionsItem(TypedDict):
    function: str
    self_pct: float
    self_weight: int
    total_pct: float
    total_weight: int


class PerfRecordQueryResultFunctionsItem(_PerfRecordQueryResultFunctionsItem, total=False):
    self_ms: float


class PerfRecordQueryResultLateReasonsItem(TypedDict):
    frames: int
    reason: str


class _PerfRecordQueryResultTruncated(TypedDict):
    events: int


class PerfRecordQueryResultTruncated(_PerfRecordQueryResultTruncated, total=False):
    note: str


class _PerfRecordsResult(TypedDict):
    records: List[PerfRecord]


class PerfRecordsResult(_PerfRecordsResult, total=False):
    note: str


class PerfRetention(TypedDict):
    long_d: int
    mid_d: int
    raw_h: int
    records_gb: float


class _PerfRetentionResult(TypedDict):
    changed: bool
    retention: PerfRetention
    root: str


class PerfRetentionResult(_PerfRetentionResult, total=False):
    pruned: PerfRetentionResultPruned


class PerfRetentionResultPruned(TypedDict):
    record_bytes: int
    records: int
    segment_bytes: int
    segments: int


_PerfSeriesResult = TypedDict("_PerfSeriesResult", {
    "device": "str",
    "from": "int",
    "records": "List[PerfRecord]",
    "series": "List[PerfSeriesResultSeriesItem]",
    "to": "int",
})


class PerfSeriesResult(_PerfSeriesResult, total=False):
    note: str


class PerfSeriesResultSeriesItem(TypedDict):
    metric: str
    points: List[PerfSeriesResultSeriesItemPointsItem]
    raw: bool
    step_ms: int
    tier: Literal["raw", "mid", "long"]
    unit: Optional[str]


class PerfSeriesResultSeriesItemPointsItem(TypedDict):
    count: int
    max: float
    mean: float
    min: float
    p95: float
    t: int


class _PerfWatchResult(TypedDict):
    cursor: str
    device: str
    samples: List[PerfWatchResultSamplesItem]


class PerfWatchResult(_PerfWatchResult, total=False):
    missed_possible: bool
    more: bool
    note: str


class PerfWatchResultSamplesItem(TypedDict):
    t: int
    values: Dict[str, Any]


class PhoneCallResultItem(TypedDict):
    direction: Literal["inbound", "outbound"]
    number: str
    state: str


class _PinchResult(TypedDict):
    distance_end: float
    distance_start: float
    rotation_degrees: float
    scale: float


class PinchResult(_PinchResult, total=False):
    system_alerts: Dict[str, Any]


class PlanCancelResult(TypedDict):
    canceled: bool
    run: str
    status: Literal["running"]


class PlanListResult(TypedDict):
    count: int
    dir: str
    plans: List[PlanListResultPlansItem]


class _PlanListResultPlansItem(TypedDict):
    path: str
    plan: str


class PlanListResultPlansItem(_PlanListResultPlansItem, total=False):
    error: str
    name: str
    steps: int


class _PlanRunResult(TypedDict):
    device: str
    duration_ms: int
    ended_ms: int
    pid: int
    plan: str
    run: str
    started_ms: int
    status: Literal["passed", "failed", "canceled", "interrupted", "skipped"]
    steps: List[PlanRunResultStepsItem]


class PlanRunResult(_PlanRunResult, total=False):
    diverged_step: int
    error: str
    screens: PlanRunResultScreens


class _PlanRunResultScreens(TypedDict):
    dir: str


class PlanRunResultScreens(_PlanRunResultScreens, total=False):
    compared: int
    warnings: List[str]
    written: int


class _PlanRunResultStepsItem(TypedDict):
    attempts: int
    calls: List[PlanRunResultStepsItemCallsItem]
    duration_ms: int
    end_ms: int
    index: int
    start_ms: int
    status: Literal["passed", "skipped", "failed", "interrupted"]
    tool: str


class PlanRunResultStepsItem(_PlanRunResultStepsItem, total=False):
    capture_error: str
    capture_file: str
    device: str
    divergence: PlanRunResultStepsItemDivergence
    error: str
    expectations: List[PlanRunResultStepsItemExpectationsItem]
    expected_failure: bool
    ignored: List[str]
    label: str
    section: PlanRunResultStepsItemSection
    skip_reason: str
    source: str


class PlanRunResultStepsItemCallsItem(TypedDict):
    args: Dict[str, Any]
    method: str


class _PlanRunResultStepsItemDivergence(TypedDict):
    changed: List[PlanRunResultStepsItemDivergenceChangedItem]
    missing: List[ScreenElement]
    unexpected: List[ScreenElement]


class PlanRunResultStepsItemDivergence(_PlanRunResultStepsItemDivergence, total=False):
    expected_screenshot: str
    found_screenshot: str
    screenshot_error: str
    windows_missing: List[str]
    windows_unexpected: List[str]


class PlanRunResultStepsItemDivergenceChangedItem(TypedDict):
    expected: ScreenElement
    found: ScreenElement


class _PlanRunResultStepsItemExpectationsItem(TypedDict):
    label: str
    passed: bool


class PlanRunResultStepsItemExpectationsItem(_PlanRunResultStepsItemExpectationsItem, total=False):
    error: str


class PlanRunResultStepsItemSection(TypedDict):
    device_count: int
    hold_ms: int
    lock: str
    steps: List[PlanRunResultStepsItemSectionStepsItem]
    wait_ms: int


class _PlanRunResultStepsItemSectionStepsItem(TypedDict):
    attempts: int
    index: int
    status: str
    tool: str


class PlanRunResultStepsItemSectionStepsItem(_PlanRunResultStepsItemSectionStepsItem, total=False):
    error: str
    ignored: List[str]
    skip_reason: str


class PlanRunsResult(TypedDict):
    days: int
    failures: List[PlanRunsResultFailuresItem]
    plans: List[PlanRunsResultPlansItem]
    runs: List[PlanRunsResultRunsItem]
    total: int


class PlanRunsResultFailuresItem(TypedDict):
    count: int
    devices: List[str]
    error: str
    first_started_ms: int
    index: Optional[int]
    label: Optional[str]
    last_run: str
    last_started_ms: int
    plan: str
    tool: Optional[str]


class PlanRunsResultPlansItem(TypedDict):
    average_ms: Optional[int]
    deviation_ms: Optional[int]
    failed: int
    last_ms: int
    last_started_ms: int
    last_status: str
    pass_rate: Optional[float]
    passed: int
    plan: str
    runs: int
    steps: List[PlanRunsResultPlansItemStepsItem]


class _PlanRunsResultPlansItemStepsItem(TypedDict):
    average_ms: Optional[int]
    deviation_ms: Optional[int]
    failed: int
    index: int
    last_ms: int
    last_started_ms: int
    last_status: str
    pass_rate: Optional[float]
    passed: int
    tool: str


class PlanRunsResultPlansItemStepsItem(_PlanRunsResultPlansItemStepsItem, total=False):
    label: str


class _PlanRunsResultRunsItem(TypedDict):
    device: Optional[str]
    plan: Optional[str]
    run: str
    started_ms: int
    status: str
    steps: int


class PlanRunsResultRunsItem(_PlanRunsResultRunsItem, total=False):
    duration_ms: int
    ended_ms: int
    error: str
    failed_step: PlanRunsResultRunsItemFailedStep


class _PlanRunsResultRunsItemFailedStep(TypedDict):
    index: int
    tool: str


class PlanRunsResultRunsItemFailedStep(_PlanRunsResultRunsItemFailedStep, total=False):
    label: str


class _PlanStatusResult(TypedDict):
    run: str
    status: Literal["running", "passed", "failed", "canceled", "interrupted", "skipped"]


class PlanStatusResult(_PlanStatusResult, total=False):
    device: str
    duration_ms: int
    ended_ms: int
    error: str
    plan: str
    started_ms: int
    steps: List[Dict[str, Any]]


class PlanSuiteResult(TypedDict):
    canceled: int
    device: str
    dir: str
    duration_ms: int
    errors: int
    failed: int
    interrupted: int
    not_run: int
    passed: int
    report: str
    reruns: List[str]
    results: List[PlanSuiteResultResultsItem]
    skipped: int
    started_ms: int
    status: Literal["passed", "failed"]
    suite: str
    total: int


class _PlanSuiteResultResultsItem(TypedDict):
    index: int
    path: str
    plan: str
    status: Literal["passed", "skipped", "failed", "canceled", "interrupted", "error", "not_run"]


class PlanSuiteResultResultsItem(_PlanSuiteResultResultsItem, total=False):
    duration_ms: int
    error: str
    name: str
    record: str
    rerun: str
    run: str


class PoolDeleteResult(TypedDict):
    deleted: List[str]
    name: str
    removed: List[str]
    shut_down: List[str]


class PoolDrainResult(TypedDict):
    assigned: List[str]
    cleanup_pending: List[str]
    drained: List[str]
    draining: bool
    errors: List[str]
    name: str
    quarantined: List[str]


class PoolRunResult(TypedDict):
    passes: List[PoolRunResultPassesItem]


class _PoolRunResultPassesItem(TypedDict):
    pool: str


class PoolRunResultPassesItem(_PoolRunResultPassesItem, total=False):
    actions: List[Dict[str, Any]]
    booted: List[str]
    created: List[str]
    error: str
    errors: List[str]
    failed: List[PoolRunResultPassesItemFailedItem]
    held_by: str
    quarantined: List[str]
    removed: List[str]
    verdict: Literal["admit", "hold", "backoff"]


class PoolRunResultPassesItemFailedItem(TypedDict):
    device: str
    error: str


class PoolSetResult(TypedDict):
    created: bool
    name: str
    path: str
    pool: PoolSetResultPool


class _PoolSetResultPool(TypedDict):
    candidates: List[str]
    idle_ttl_s: int
    max_uses: int
    park: bool
    platform: Literal["android", "ios"]
    quarantine_after: int
    reset: str
    warm_min: int


class PoolSetResultPool(_PoolSetResultPool, total=False):
    max: int
    requirements: Dict[str, Any]


class PoolsResult(TypedDict):
    pools: List[PoolsResultPoolsItem]


class _PoolsResultPoolsItem(TypedDict):
    name: str


class PoolsResultPoolsItem(_PoolsResultPoolsItem, total=False):
    candidates: List[str]
    draining: bool
    error: str
    held_by: Optional[str]  # None or absent: no value
    idle_ttl_s: int
    max: Optional[int]  # None or absent: no value
    max_uses: int
    members: List[PoolsResultPoolsItemMembersItem]
    next: List[PoolsResultPoolsItemNextItem]
    park: bool
    platform: Literal["android", "ios"]
    quarantine_after: int
    requirements: Optional[Dict[str, Any]]  # None or absent: no value
    reset: str
    verdict: Literal["admit", "hold", "backoff"]
    warm_min: int


class PoolsResultPoolsItemMembersItem(TypedDict):
    created: bool
    failures: int
    id: str
    idle_since_s: int
    lost: bool
    parked: bool
    platform: Literal["android", "ios"]
    state: Literal["creating", "warming", "idle", "assigned", "resetting", "quarantined", "destroying"]
    uses: int


class _PoolsResultPoolsItemNextItem(TypedDict):
    action: Literal["boot", "park", "unpark", "shutdown", "retire", "replace"]


class PoolsResultPoolsItemNextItem(_PoolsResultPoolsItemNextItem, total=False):
    count: int
    id: str
    reason: str


class _PortReverseResult(TypedDict):
    reverses: List[PortReverseResultReversesItem]
    running: bool


class PortReverseResult(_PortReverseResult, total=False):
    note: str


class _PortReverseResultReversesItem(TypedDict):
    active: Optional[bool]
    device_port: int
    host_port: int
    recorded: bool


class PortReverseResultReversesItem(_PortReverseResultReversesItem, total=False):
    reachable: Optional[bool]  # None or absent: no value
    unreachable_reason: str


class _PrefsBatchResult(TypedDict):
    app: Literal["untouched", "stopped", "relaunched"]
    keys: List[str]
    store: str
    visible: Literal["now", "after_relaunch"]


class PrefsBatchResult(_PrefsBatchResult, total=False):
    note: str


class _PrefsDeleteResult(TypedDict):
    app: Literal["untouched", "stopped", "relaunched"]
    key: str
    store: str
    visible: Literal["now", "after_relaunch"]


class PrefsDeleteResult(_PrefsDeleteResult, total=False):
    note: str


class _PrefsReadResultItem(TypedDict):
    store: Store


class PrefsReadResultItem(_PrefsReadResultItem, total=False):
    error: str
    values: Dict[str, Dict[str, Any]]


class _PrefsWatchResult(TypedDict):
    cursor: str
    events: List[PrefsWatchResultEventsItem]


class PrefsWatchResult(_PrefsWatchResult, total=False):
    ended: bool
    missed: int
    reset: bool


class PrefsWatchResultEventsItem(TypedDict):
    at: str
    key: str
    new: Optional[Dict[str, Any]]
    old: Optional[Dict[str, Any]]
    store: str


class _PrefsWriteResult(TypedDict):
    app: Literal["untouched", "stopped", "relaunched"]
    key: str
    store: str
    visible: Literal["now", "after_relaunch"]


class PrefsWriteResult(_PrefsWriteResult, total=False):
    note: str


class _PrivacyResult(TypedDict):
    action: Literal["grant", "revoke", "deny", "reset", "read"]
    backend_used: Literal["native", "stock"]
    bundle_id: str
    granted: bool
    service: str
    states: Dict[str, PrivacyResultStatesValue]


class PrivacyResult(_PrivacyResult, total=False):
    app_ops: Dict[str, Optional[str]]
    commands: List[str]
    fallback_reason: str
    installed: bool
    permissions: Dict[str, Optional[bool]]
    target_sdk: Optional[int]  # None or absent: no value


class _PrivacyResultStatesValue(TypedDict):
    state: Optional[Literal["granted", "denied", "limited", "provisional", "ephemeral", "not_determined"]]


class PrivacyResultStatesValue(_PrivacyResultStatesValue, total=False):
    auth_value: Optional[int]  # None or absent: no value
    authorization: Optional[int]  # None or absent: no value
    error: str
    flags: List[str]
    granted: Optional[bool]  # None or absent: no value
    service: str
    settings: Optional[PrivacyResultStatesValueSettings]  # None or absent: no value


class PrivacyResultStatesValueSettings(TypedDict):
    alert: Optional[bool]
    badge: Optional[bool]
    lock_screen: Optional[bool]
    notification_center: Optional[bool]
    sound: Optional[bool]
    style: Literal["none", "banner", "alert"]


class _ProcessesResultItem(TypedDict):
    cpu: float
    elapsed: str
    name: str
    path: str
    pid: int
    ppid: int
    rss_kb: int


class ProcessesResultItem(_ProcessesResultItem, total=False):
    package: Optional[str]  # None or absent: no value


class Profile(TypedDict):
    density: ProfileDensity
    fold: Optional[ProfileFold]
    form_factor: str
    height: float
    inputs: List[str]
    platform: str
    shape: str
    sub_platform: Optional[str]
    width: float


class ProfileDensity(TypedDict):
    unit: Literal["dpi", "scale"]
    value: float


class ProfileFold(TypedDict):
    angle: float
    folded_height: float
    folded_width: float


class ProfileResult(TypedDict, total=False):
    already: int
    applied: Dict[str, Optional[bool]]
    disabled: int
    enabled: int
    failed: List[str]
    name: str
    not_loaded: List[str]
    posters_stopped: int


class ProfileVmResult(TypedDict):
    dropped: int
    duration_ms: int
    folded: str
    kernel_symbols: bool
    limits: List[str]
    missed_rounds: int
    overhead: ProfileVmResultOverhead
    platform: str
    rate_hz: float
    raw: str
    requested_hz: float
    rounds: int
    samples: int
    shares: ProfileVmResultShares
    slowed: int
    top: List[ProfileVmResultTopItem]
    trace: str
    unreadable: int
    vcpus: int


class ProfileVmResultOverhead(TypedDict):
    fraction: float
    per_sample_ns: int


class ProfileVmResultShares(TypedDict):
    idle: int
    kernel: int
    kernel_of_busy: float
    user: int


class ProfileVmResultTopItem(TypedDict):
    function: str
    kind: Literal["kernel", "native", "jit", "unknown"]
    samples: int
    share_of_busy: float


class _PrototypeExportResult(TypedDict):
    bytes: int
    format: Literal["compose", "swiftui", "embed", "web"]
    id: Any
    sha256: str
    warnings: List[str]


class PrototypeExportResult(_PrototypeExportResult, total=False):
    device: str
    device_revision: int
    frame: str
    icons_missing: List[str]
    images_missing: List[str]
    name: str
    package: str
    path: str
    requires: List[str]
    revision: int
    revisions: List[int]
    source: str


class PrototypeLaunchResult(TypedDict):
    backend_used: str
    pid: int
    prototype: PrototypeLaunchResultPrototype


class _PrototypeLaunchResultPrototype(TypedDict):
    agent_version: str
    capabilities: List[str]
    port: int
    protocol_version: int
    token: str


class PrototypeLaunchResultPrototype(_PrototypeLaunchResultPrototype, total=False):
    app_instance_id: str


class _PrototypeResult(TypedDict):
    backend_used: Literal["native"]


class PrototypeResult(_PrototypeResult, total=False):
    advanced_ms: int
    bytes: int
    cleared: int
    connected: bool
    deleted: bool
    delivered: str
    device: Union[str, Dict[str, Any]]
    device_revision: Optional[int]  # None or absent: no value
    dismissed: List[str]
    ended: List[str]
    event: Optional[PrototypeResultEvent]  # None or absent: no value
    fired: Optional[int]  # None or absent: no value
    id: str
    into: str
    item: str
    items: List[Dict[str, Any]]
    media_sent: str
    path: str
    pin: Optional[Dict[str, Any]]  # None or absent: no value
    pin_error: str
    preview: PrototypeResultPreview
    prototypes: Union[List[PrototypeResultPrototypesItem], Dict[str, Any]]
    queued: str
    removed: List[str]
    restarted: bool
    revision: int
    saved: Optional[Union[Dict[str, Any], List[Dict[str, Any]]]]  # None or absent: no value
    screen: Optional[PrototypeResultScreen]  # None or absent: no value
    sha256: str
    simulated: bool
    stood_in: List[Dict[str, Any]]
    supported_commands: Optional[List[str]]  # None or absent: no value
    timed_out: bool
    uploaded: List[str]
    via: Literal["host_art", "ctrlproxy", "prototype_agent"]
    waited_ms: int


class PrototypeResultEvent(TypedDict):
    kind: str
    name: Optional[str]
    payload: Any
    sequence: int


class _PrototypeResultPreview(TypedDict):
    running: bool


class PrototypeResultPreview(_PrototypeResultPreview, total=False):
    page_url: str
    port: int
    url: str


class PrototypeResultPrototypesItem(TypedDict):
    events: Optional[PrototypeResultPrototypesItemEvents]
    id: str
    revision: Optional[int]
    revisions: List[PrototypeResultPrototypesItemRevisionsItem]
    shown: bool


class PrototypeResultPrototypesItemEvents(TypedDict):
    dropped: int
    last_sequence: Optional[int]
    pending: int


class PrototypeResultPrototypesItemRevisionsItem(TypedDict):
    bytes: int
    device_revision: Optional[int]
    operation: Literal["show", "patch"]
    revision: int
    time_ms: int


class PrototypeResultScreen(TypedDict):
    drawn: bool
    first_frame_ms: Optional[float]
    last_frame_ms: Optional[float]
    settled: bool
    texts: List[str]


class _PrototypeRunResult(TypedDict):
    id: str
    ok: bool
    screen: PrototypeRunResultScreen
    status: Literal["done", "step_failed"]
    steps: List[PrototypeRunResultStepsItem]


class PrototypeRunResult(_PrototypeRunResult, total=False):
    browser: str
    error: str


class PrototypeRunResultScreen(TypedDict):
    clock_ms: float
    data: Any
    nodes: List[PrototypeRunResultScreenNodesItem]
    pages: Dict[str, Any]
    shown: bool
    stacks: Dict[str, Any]
    state: Dict[str, Any]


class _PrototypeRunResultScreenNodesItem(TypedDict):
    type: str


class PrototypeRunResultScreenNodesItem(_PrototypeRunResultScreenNodesItem, total=False):
    conditional: bool
    id: str
    testTag: str
    text: str


class _PrototypeRunResultStepsItem(TypedDict):
    clock_ms: float
    ok: bool
    step: str


class PrototypeRunResultStepsItem(_PrototypeRunResultStepsItem, total=False):
    error: str
    event: Dict[str, Any]
    images_missing: List[str]
    screen: Dict[str, Any]
    screenshot: Dict[str, Any]


class _PrototypeStampResult(TypedDict):
    assets: List[str]
    assets_missing: List[str]
    duration_ms: int
    icon: Literal["asset", "monogram", "template"]
    icon_background: str
    id: str
    label: str
    link_scheme: str
    path: str
    permissions: List[str]
    platform: Literal["android", "ios"]
    template: PrototypeStampResultTemplate


class PrototypeStampResult(_PrototypeStampResult, total=False):
    bundle_id: str
    bytes: int
    package: str
    sha256: str
    signer: str
    splash_background: str


class PrototypeStampResultTemplate(TypedDict):
    name: str
    path: str
    sha256: str


class _PullFileResult(TypedDict):
    backend_used: Literal["native", "stock"]


class PullFileResult(_PullFileResult, total=False):
    apks: List[PullFileResultApksItem]
    bundle_id: str
    bytes: int
    device_path: str
    fallback_reason: str
    host_path: str


class PullFileResultApksItem(TypedDict):
    bytes: int
    device_path: str
    host_path: str


class _PushFileResult(TypedDict):
    backend_used: Literal["native", "stock"]
    bytes: int
    device_path: str
    host_path: str


class PushFileResult(_PushFileResult, total=False):
    fallback_reason: str


class _PushReadinessResult(TypedDict):
    backend_used: Literal["native", "stock"]
    bundle_id: str
    checks: List[PushReadinessResultChecksItem]
    failing: List[str]
    platform: Literal["android", "ios"]
    ready: bool
    unknown: List[str]


class PushReadinessResult(_PushReadinessResult, total=False):
    fallback_reason: str


class PushReadinessResultChecksItem(TypedDict):
    hint: Optional[str]
    name: str
    ok: Optional[bool]
    value: Any


Rate = TypedDict("Rate", {
    "1m": "Optional[float]",
    "1s": "Optional[float]",
})


class ReadResult(TypedDict):
    base64: str
    bytes: int
    text: Optional[str]


class Reading(TypedDict):
    area_id: int
    id: str
    property: str
    status: str
    value: Any


class ReadyResult(TypedDict):
    capacity: ReadyResultCapacity
    ready: bool
    reasons: List[str]


class ReadyResultCapacity(TypedDict):
    android: ReadyResultCapacityAndroid
    ios: ReadyResultCapacityIos


class ReadyResultCapacityAndroid(TypedDict):
    free: Optional[int]
    max: Optional[int]


class ReadyResultCapacityIos(TypedDict):
    free: Optional[int]
    max: Optional[int]


class _Receipt(TypedDict):
    profile: str
    session: str


class Receipt(_Receipt, total=False):
    acquisition: ReceiptAcquisition
    label: str
    owner: str
    release: ReceiptRelease


class _ReceiptAcquisition(TypedDict):
    admission: Literal["reuse", "create"]
    outcome: Literal["pending", "ready", "failed"]
    started_at_ms: int


class ReceiptAcquisition(_ReceiptAcquisition, total=False):
    admission_wait_ms: int
    api_level: int
    apps_ms: int
    baseline: ReceiptAcquisitionBaseline
    boot_ms: int
    completed_at_ms: int
    create_ms: int
    device_type: str
    earlier_profiles: ReceiptAcquisitionEarlierProfiles
    profile: ReceiptAcquisitionProfile
    queue_ms: int
    ready_ms: int
    reasons: List[str]
    reset_baseline: ReceiptAcquisitionResetBaseline
    restore_ms: int
    settle_ms: int
    total_ms: int
    verdict: str


class _ReceiptAcquisitionBaseline(TypedDict):
    kind: Literal["snapshot", "golden"]
    name: str


class ReceiptAcquisitionBaseline(_ReceiptAcquisitionBaseline, total=False):
    golden: str


class _ReceiptAcquisitionEarlierProfiles(TypedDict):
    names: List[Literal["slim", "slim-wallpaper", "automobile"]]


class ReceiptAcquisitionEarlierProfiles(_ReceiptAcquisitionEarlierProfiles, total=False):
    error: str


_ReceiptAcquisitionProfile = TypedDict("_ReceiptAcquisitionProfile", {
    "from": "Literal[\"golden\", \"request\"]",
    "name": "Literal[\"slim\", \"slim-wallpaper\", \"automobile\", \"none\"]",
})


class ReceiptAcquisitionProfile(_ReceiptAcquisitionProfile, total=False):
    error: str


class _ReceiptAcquisitionResetBaseline(TypedDict):
    kind: Literal["created", "recorded", "admission", "no_baseline"]


class ReceiptAcquisitionResetBaseline(_ReceiptAcquisitionResetBaseline, total=False):
    error: str
    unverified: bool


class _ReceiptRelease(TypedDict):
    disposition: str
    outcome: str
    revert: ReceiptReleaseRevert
    started_at_ms: int


class ReceiptRelease(_ReceiptRelease, total=False):
    completed_at_ms: int
    fallback_reason: str
    phases: Dict[str, int]
    retired: bool
    total_ms: int


class ReceiptReleaseRevert(TypedDict):
    diverged: int
    revert_failed: int
    reverted: int


class _ReclaimResult(TypedDict):
    count: int
    dry_run: bool
    kept: List[ReclaimResultKeptItem]
    note: str
    notes: List[str]
    plan_token: str
    reclaimable_bytes: int
    rule: Dict[str, Any]
    selected: List[StorageItem]


class ReclaimResult(_ReclaimResult, total=False):
    done: int
    executed: bool
    freed_bytes: int
    needs_confirmation: bool
    next: str
    results: List[ReclaimResultResultsItem]
    status: Literal["replanned"]
    unknown: List[str]


class ReclaimResultKeptItem(TypedDict):
    bytes: Optional[int]
    id: str
    kind: Optional[str]
    name: str
    platform: Optional[str]
    why: str


class _ReclaimResultResultsItem(TypedDict):
    action: Literal["delete", "remove_stub", "recording_delete", "tooling_cleanup"]
    id: str
    kind: Optional[str]
    platform: Optional[str]
    status: str


class ReclaimResultResultsItem(_ReclaimResultResultsItem, total=False):
    freed_bytes: int
    reason: str


class Record(TypedDict):
    app: Optional[str]
    bytes: int
    device: str
    file: str
    format: str
    id: str
    kind: str
    open_with: Optional[str]
    path: str
    platform: str
    summary: Dict[str, Any]
    t0: int
    t1: int
    tool: str
    tool_version: Optional[str]


class _RecordCallsResult(TypedDict):
    device: str
    recording: bool


class RecordCallsResult(_RecordCallsResult, total=False):
    already_active: bool
    calls: int
    duration_ms: int
    name: Optional[str]  # None or absent: no value
    plan: str
    screens: Optional[RecordCallsResultScreens]  # None or absent: no value
    started_ms: int
    steps: int
    touches: bool
    warnings: List[str]


class RecordCallsResultScreens(TypedDict):
    dir: str
    written: int


class _RecordMarkResult(TypedDict):
    t_ns: Optional[int]


class RecordMarkResult(_RecordMarkResult, total=False):
    marked: List[RecordMarkResultMarkedItem]
    ring_t_ns: int


class RecordMarkResultMarkedItem(TypedDict):
    id: str
    t_ns: int


class _RecordRingResult(TypedDict):
    armed: bool
    device: str


class RecordRingResult(_RecordRingResult, total=False):
    bytes: int
    error: str
    evicted: int
    fill: int
    held_ns: int
    logs: bool
    markers: int
    note: str
    owner: int
    saves: int
    seconds: int
    segments: int
    video: Video


class RecordSaveResult(TypedDict):
    bytes: int
    device: str
    dir: str
    id: str
    keep: bool
    markers: int
    origin: Dict[str, Any]
    segments: int
    span: RecordSaveResultSpan
    tfdt_base_ns: int


class RecordSaveResultSpan(TypedDict):
    t0_ns: int
    t1_ns: int


class _RecordStartResult(TypedDict):
    device: str
    dir: str
    fps: float
    id: str
    lease_s: Optional[int]
    lease_token: str
    max_duration_s: Optional[int]
    max_size: Optional[float]
    shared_encoder: bool
    state: str


class RecordStartResult(_RecordStartResult, total=False):
    bitrate: int
    bitrate_note: str
    display: str
    hold: Hold
    reason: str
    screen_note: str


class _RecordStatusResult(TypedDict):
    device: str
    files_cursor: Optional[int]
    id: str
    keep: bool
    markers: int
    name: str
    shared_encoder: bool
    span: RecordStatusResultSpan
    state: Literal["recording", "finalizing", "complete", "partial"]
    t_ns: int
    video: Optional[Video]
    warnings: List[str]


class RecordStatusResult(_RecordStatusResult, total=False):
    dir: str
    elsewhere: bool
    error: str
    holds: List[RecordStatusResultHoldsItem]
    holds_error: str
    holds_expired: List[RecordStatusResultHoldsExpiredItem]
    lease_expires_in_s: float
    lease_s: Optional[int]  # None or absent: no value


class RecordStatusResult2(TypedDict):
    ring: Union[str, Dict[str, Any]]
    takes: List[RecordStatusResult2TakesItem]


class _RecordStatusResult2TakesItem(TypedDict):
    device: str
    files_cursor: Optional[int]
    id: str
    keep: bool
    markers: int
    name: str
    shared_encoder: bool
    span: RecordStatusResult2TakesItemSpan
    state: Literal["recording", "finalizing", "complete", "partial"]
    t_ns: int
    video: Optional[Video]
    warnings: List[str]


class RecordStatusResult2TakesItem(_RecordStatusResult2TakesItem, total=False):
    dir: str
    elsewhere: bool
    error: str
    holds: List[RecordStatusResult2TakesItemHoldsItem]
    holds_error: str
    holds_expired: List[RecordStatusResult2TakesItemHoldsExpiredItem]
    lease_expires_in_s: float
    lease_s: Optional[int]  # None or absent: no value


class RecordStatusResult2TakesItemHoldsExpiredItem(TypedDict):
    ended_unix_ms: int
    label: Optional[str]


class RecordStatusResult2TakesItemHoldsItem(TypedDict):
    label: Optional[str]
    ttl_s: int
    until_unix_ms: Optional[int]


class RecordStatusResult2TakesItemSpan(TypedDict):
    t0_ns: int
    t1_ns: int


class RecordStatusResultHoldsExpiredItem(TypedDict):
    ended_unix_ms: int
    label: Optional[str]


class RecordStatusResultHoldsItem(TypedDict):
    label: Optional[str]
    ttl_s: int
    until_unix_ms: Optional[int]


class RecordStatusResultSpan(TypedDict):
    t0_ns: int
    t1_ns: int


class _RecordTrackAppendResult(TypedDict):
    bytes: int
    count: int
    id: str
    moved: int
    redacted_fields: int
    repeated: bool
    track: str
    written: int


class RecordTrackAppendResult(_RecordTrackAppendResult, total=False):
    warning: str


class RecordingAttachResult(TypedDict):
    attached: RecordingAttachResultAttached
    attachment_count: int
    id: str


class _RecordingAttachResultAttached(TypedDict):
    kind: str
    name: str
    path: str
    t0_ns: int
    t1_ns: int


class RecordingAttachResultAttached(_RecordingAttachResultAttached, total=False):
    record_id: str
    source: str


class RecordingDeleteResult(TypedDict):
    deleted: str


class _RecordingEventsResult(TypedDict):
    id: str
    next_cursor: Optional[str]
    redacted: bool
    rows: List[Dict[str, Any]]
    track: Literal["events", "logs", "network", "perf", "signposts", "client"]


class RecordingEventsResult(_RecordingEventsResult, total=False):
    source: str
    warnings: List[str]


class _RecordingExportResult(TypedDict):
    bytes: int
    format: Literal["har", "perfetto", "automobile_plan", "webm", "mp4", "bundle"]
    id: str
    path: str
    redacted: bool
    warnings: List[str]


class RecordingExportResult(_RecordingExportResult, total=False):
    audio: bool
    clipped: int
    copied: bool
    duration_ns: int
    entries: int
    rows: RecordingExportResultRows
    skipped: int
    start_ns: int


class RecordingExportResultRows(TypedDict):
    client: int
    events: int
    flows: int
    logs: int
    samples: int
    signposts: int


class _RecordingFilesResult(TypedDict):
    cursor: int
    files: List[RecordingFilesResultFilesItem]
    final: bool
    id: str
    skipped: List[str]
    state: Literal["recording", "finalizing", "complete", "partial"]
    superseded: List[RecordingFilesResultSupersededItem]
    unreadable: List[str]


class RecordingFilesResult(_RecordingFilesResult, total=False):
    holds: List[RecordingFilesResultHoldsItem]
    holds_error: str
    holds_expired: List[RecordingFilesResultHoldsExpiredItem]
    more: bool
    reset: bool
    seal_error: str


class _RecordingFilesResultFilesItem(TypedDict):
    bytes: int
    kind: Literal["manifest", "video", "track", "index", "log", "audio", "attachment"]
    path: str
    promise: Literal["sealed", "growing", "provisional"]
    version: int


class RecordingFilesResultFilesItem(_RecordingFilesResultFilesItem, total=False):
    sha256: str


class RecordingFilesResultHoldsExpiredItem(TypedDict):
    ended_unix_ms: int
    label: Optional[str]


class RecordingFilesResultHoldsItem(TypedDict):
    label: Optional[str]
    ttl_s: int
    until_unix_ms: Optional[int]


class RecordingFilesResultSupersededItem(TypedDict):
    by: Optional[str]
    path: str


class _RecordingFrameResult(TypedDict):
    height: float
    requested_t_ns: int
    source: Literal["segments", "webm"]
    t_ns: int
    width: float


class RecordingFrameResult(_RecordingFrameResult, total=False):
    display: str
    format: str
    image_height: float
    image_width: float
    jpeg: str
    path: str
    png: str


class RecordingHoldResult(TypedDict):
    hold: str
    id: str
    label: Optional[str]
    ttl_s: int
    until_unix_ms: Optional[int]


class _RecordingMotionResult(TypedDict):
    rows: int
    same: bool
    steps: List[RecordingMotionResultStepsItem]
    tolerance: RecordingMotionResultTolerance


class RecordingMotionResult(_RecordingMotionResult, total=False):
    diverged_step: int
    frames: RecordingMotionResultFrames


class RecordingMotionResultFrames(TypedDict):
    after_t_ns: int
    before_t_ns: int


class _RecordingMotionResultStepsItem(TypedDict):
    step: int
    what: Literal["tap", "long_press", "swipe"]


class RecordingMotionResultStepsItem(_RecordingMotionResultStepsItem, total=False):
    after: RecordingMotionResultStepsItemAfter
    after_began_ms: int
    before: RecordingMotionResultStepsItemBefore
    before_began_ms: int
    divergence: RecordingMotionResultStepsItemDivergence


class RecordingMotionResultStepsItemAfter(TypedDict):
    at_lift_pt: float
    first_moved_ms: Optional[int]
    moved_pt: float
    off_finger_pt: float
    settled_ms: int


class RecordingMotionResultStepsItemBefore(TypedDict):
    at_lift_pt: float
    first_moved_ms: Optional[int]
    moved_pt: float
    off_finger_pt: float
    settled_ms: int


class RecordingMotionResultStepsItemDivergence(TypedDict):
    after: List[List[float]]
    after_pt: float
    before: List[List[float]]
    before_pt: float
    bottom_pt: float
    from_ms: int
    top_pt: float
    worst_ms: int


class RecordingMotionResultTolerance(TypedDict):
    ms: int
    points: float


class _RecordingReleaseResult(TypedDict):
    hold: str
    id: str
    released: bool


class RecordingReleaseResult(_RecordingReleaseResult, total=False):
    expired_unix_ms: int


class RecordingSummary(TypedDict):
    device: str
    id: str
    keep: bool
    label: Optional[str]
    markers: int
    name: str
    origin: Dict[str, Any]
    platform: Optional[Literal["ios", "android"]]
    span: RecordingSummarySpan
    started_unix_ms: int
    state: str
    video: Optional[Video]
    warnings: List[str]


class RecordingSummarySpan(TypedDict):
    t0_ns: int
    t1_ns: int


class RecordingTrackImportResult(TypedDict):
    ambiguous: int
    bytes: int
    count: int
    id: str
    jumped: int
    moved: int
    redacted_fields: int
    replaced: bool
    skipped: int
    track: str
    unchanged: bool
    written: int


class RecordingsResult(TypedDict):
    next_cursor: Optional[str]
    recordings: List[RecordingSummary]


_RelocateResult = TypedDict("_RelocateResult", {
    "bytes": "int",
    "clones": "bool",
    "device": "str",
    "dry_run": "bool",
    "executed": "bool",
    "files": "int",
    "from": "str",
    "keeps_holes": "bool",
    "needs_bytes": "int",
    "plan_token": "str",
    "resumes": "bool",
    "to": "str",
})


class RelocateResult(_RelocateResult, total=False):
    backend_used: str
    blocked: str
    copied: Literal["reflink", "sparse copy", "copy"]
    fallback_reason: str
    free_bytes: int
    next: str
    note: str
    previous_udid: str
    relocated: RelocateResultRelocated
    repathed: RelocateResultRepathed
    udid: str


class _RelocateResultRelocated(TypedDict):
    checkpointed: int
    files: int
    links: int
    relocate_s: float
    verified: int


class RelocateResultRelocated(_RelocateResultRelocated, total=False):
    checkpoint_failed: List[str]
    reindexed: List[str]


class RelocateResultRepathed(TypedDict):
    dropped: int
    files: int
    left: List[str]
    links: int


class _RenameResult(TypedDict):
    device: str
    name: str
    previous: str


class RenameResult(_RenameResult, total=False):
    note: str


class RepairInputResult(TypedDict):
    after: RepairInputResultAfter
    before: RepairInputResultBefore
    elapsed_ms: int


class RepairInputResultAfter(TypedDict):
    dtuhidd_active: Optional[bool]
    path: Literal["legacy", "dtuhidd", "unknown"]


class RepairInputResultBefore(TypedDict):
    dtuhidd_active: Optional[bool]
    path: Literal["legacy", "dtuhidd", "unknown"]


class _Requirement(TypedDict):
    platform: Literal["android", "ios"]


class Requirement(_Requirement, total=False):
    apps: List[str]
    form_factor: str
    hardware: RequirementHardware
    os: RequirementOs
    state: str
    sub_platform: str


class RequirementHardware(TypedDict, total=False):
    archetype: str
    exact: str
    family: str


class RequirementOs(TypedDict, total=False):
    api_level: int
    api_level_min: int
    exact: str
    major: int
    minimum: str


class _RequirementResolveResult(TypedDict):
    matches: List[RequirementResolveResultMatchesItem]


class RequirementResolveResult(_RequirementResolveResult, total=False):
    create: RequirementResolveResultCreate
    device: str
    refusal: RequirementResolveResultRefusal
    requirement: Requirement
    runtimes: List[RequirementResolveResultRuntimesItem]


class RequirementResolveResultCreate(TypedDict, total=False):
    api_level: int
    clone_of: str
    form_factor: str
    hardware: str
    runtime: str


class _RequirementResolveResultMatchesItem(TypedDict):
    booted: bool
    device: str
    held: bool


class RequirementResolveResultMatchesItem(_RequirementResolveResultMatchesItem, total=False):
    api_level: int
    form_factor: str
    hardware: str
    runtime: str


class _RequirementResolveResultRefusal(TypedDict):
    code: str
    message: str
    retryable: bool


class RequirementResolveResultRefusal(_RequirementResolveResultRefusal, total=False):
    retry_after_ms: int


class _RequirementResolveResultRuntimesItem(TypedDict):
    runtime: str


class RequirementResolveResultRuntimesItem(_RequirementResolveResultRuntimesItem, total=False):
    api_level: int
    release: str


class ResetLeft(TypedDict):
    failed: Optional[List[ResetLeftFailedItem]]
    missing: Optional[List[str]]


class ResetLeftFailedItem(TypedDict):
    error: str
    step: str
    target: str


class _ResetResult(TypedDict):
    action: str
    device: str


class ResetResult(_ResetResult, total=False):
    apply_with: str
    apps: int
    apps_ms: int
    at_baseline: bool
    capture_ms: int
    captured_unix: int
    clean: bool
    cleared: List[str]
    default_action: bool
    failed: List[ResetResultFailedItem]
    files: Optional[int]  # None or absent: no value
    files_error: str
    files_ms: int
    files_removed: Optional[List[str]]  # None or absent: no value
    forgot: bool
    ignored: List[str]
    kept: List[str]
    kept_rows: List[str]
    missing: List[str]
    plan: Dict[str, Any]
    read_ms: int
    record: str
    reset_ms: int
    settings_deleted: int
    settings_ms: int
    settings_path: str
    settings_put: int
    settings_rows: int
    uninstalled: List[str]


class ResetResultFailedItem(TypedDict):
    error: str
    step: str
    target: str


class RotaryResult(TypedDict):
    delta: float


class RotateResult(TypedDict, total=False):
    fallback_reason: str
    locked: Optional[bool]  # None or absent: no value
    note: str
    orientation: str
    rotation: Optional[float]  # None or absent: no value
    seconds: float
    shown: str
    user_rotation: Optional[float]  # None or absent: no value
    via: str


class RuntimesPartialResult(TypedDict):
    missing: List[RuntimesPartialResultMissingItem]
    runtimes: List[RuntimesPartialResultRuntimesItem]


class RuntimesPartialResultMissingItem(TypedDict):
    error: str
    platform: Literal["ios", "android"]


class _RuntimesPartialResultRuntimesItem(TypedDict):
    available: bool
    build: str
    identifier: str
    name: str
    platform: str
    version: str


class RuntimesPartialResultRuntimesItem(_RuntimesPartialResultRuntimesItem, total=False):
    availability_error: str
    availability_fix: str
    supported_device_types: List[str]


class _RuntimesResultItem(TypedDict):
    available: bool
    build: str
    identifier: str
    name: str
    platform: str
    version: str


class RuntimesResultItem(_RuntimesResultItem, total=False):
    availability_error: str
    availability_fix: str
    supported_device_types: List[str]


class _SafeAreaResult(TypedDict):
    cutouts: List[SafeAreaResultCutoutsItem]
    height: float
    insets: SafeAreaResultInsets
    platform: str
    rotation: float
    scale: Optional[float]
    source: Literal["os", "measured", "model"]
    width: float


class SafeAreaResult(_SafeAreaResult, total=False):
    cutout_path: SafeAreaResultCutoutPath
    cutouts_dp: List[Dict[str, Any]]
    cutouts_pt: List[Dict[str, Any]]
    insets_dp: Dict[str, Any]
    insets_pt: Dict[str, Any]
    measured_on: List[str]
    note: str


class SafeAreaResultCutoutPath(TypedDict):
    bounds: Optional[Dict[str, Any]]
    spec: str


class SafeAreaResultCutoutsItem(TypedDict):
    height: float
    left: float
    top: float
    width: float


class SafeAreaResultInsets(TypedDict):
    bottom: float
    left: float
    right: float
    top: float


class _Scene(TypedDict):
    camera: SceneCamera
    devices: Dict[str, SceneDevicesValue]
    duration_ms: Optional[int]
    ease: Optional[str]
    layout: str
    layouts: List[str]
    members: List[str]
    positions: Dict[str, ScenePositionsValue]
    revision: int
    views: List[str]


class Scene(_Scene, total=False):
    arranged: List[SceneArrangedItem]
    arranged_error: str


class SceneArrangedItem(TypedDict):
    device: str
    size_mm: List[float]
    x_mm: float
    yaw: float
    z_mm: float


class SceneCamera(TypedDict):
    f_number: Optional[float]
    focus: Union[str, float, Dict[str, Any]]
    lens_mm: float
    one_to_one: float
    pan_x: float
    pan_y: float
    pitch: float
    yaw: float
    zoom: float


class SceneDescribeResult(TypedDict):
    body: SceneDescribeResultBody
    camera: SceneDescribeResultCamera
    device: Optional[str]
    environment: Optional[Dict[str, Any]]
    finish: SceneDescribeResultFinish
    placement: SceneDescribeResultPlacement
    platform: Literal["ios", "android"]
    projection: SceneDescribeResultProjection
    scene_revision: int
    screens: List[SceneDescribeResultScreensItem]
    slot: SceneDescribeResultSlot
    turn: SceneDescribeResultTurn


class SceneDescribeResultBody(TypedDict):
    foldable: bool
    hinge_range: Optional[List[float]]
    id: str
    name: str
    note: str
    size_mm: List[float]
    source: Literal["published", "generic"]


class SceneDescribeResultCamera(TypedDict):
    f_number: Optional[float]
    focus: Union[str, float, Dict[str, Any]]
    lens_mm: float
    one_to_one: float
    pan_x: float
    pan_y: float
    pitch: float
    yaw: float
    zoom: float


class _SceneDescribeResultFinish(TypedDict):
    back: str
    back_color: str
    choice: str
    frame: str
    frame_color: str


class SceneDescribeResultFinish(_SceneDescribeResultFinish, total=False):
    note: str


class SceneDescribeResultPlacement(TypedDict):
    display: Literal["main", "inner", "outer"]
    face: Literal["front", "back"]
    hinge: float
    quarters: float


class SceneDescribeResultProjection(TypedDict):
    eye_mm: List[float]
    flat_screen: List[float]
    focus_mm: float
    fovy_deg: float
    from_behind: bool
    pupil_mm: float
    screen_corners: Optional[List[List[float]]]
    target_mm: List[float]
    view_proj: List[float]


class SceneDescribeResultScreensItem(TypedDict):
    center_mm: List[float]
    diagonal_in: float
    display: Literal["main", "inner", "outer"]
    face: Literal["front", "back"]
    live: bool
    ppi: float
    px: List[float]
    rect_mm: List[float]
    size_mm: List[float]


class SceneDescribeResultSlot(TypedDict):
    height: float
    width: float


class SceneDescribeResultTurn(TypedDict):
    flip: bool
    spin: float


class _SceneDevicesValue(TypedDict):
    flip: bool
    spin: float


class SceneDevicesValue(_SceneDevicesValue, total=False):
    hinge: float


class ScenePlayResult(TypedDict, total=False):
    calls: int
    devices: List[str]
    done: int
    name: str
    played: int
    running: bool
    state: Literal["planned", "finished", "stopped"]
    steps: int
    stopped: bool
    stopping: bool
    timeline: List[ScenePlayResultTimelineItem]
    total_ms: int


class ScenePlayResultTimelineItem(TypedDict):
    at_ms: int
    set: Dict[str, Any]
    step: int


class _ScenePoint(TypedDict):
    at: List[float]
    device: str
    on_screen: bool
    scene_revision: int


class ScenePoint(_ScenePoint, total=False):
    screen: ScenePointScreen
    uv: List[float]
    x: float
    y: float


class ScenePointScreen(TypedDict):
    display: Literal["main", "inner", "outer"]
    height: float
    width: float


class ScenePositionsValue(TypedDict):
    x_mm: float
    z_mm: float


class SceneRecordResult(TypedDict, total=False):
    bytes: int
    device: str
    done: int
    duration_ms: int
    encoder: bool
    fps: float
    frames: int
    frames_dir: str
    handed_off: str
    height: float
    name: str
    path: str
    rendered: int
    renderer: Literal["software", "gpu"]
    renderer_note: str
    running: bool
    source: Literal["synthetic", "live", "recording"]
    state: Literal["planned", "finished", "stopped"]
    steps: int
    stopped: bool
    stopping: bool
    warnings: List[str]
    width: float


class _SceneRenderResult(TypedDict):
    body: str
    device: Optional[str]
    frame: bool
    height: float
    renderer: str
    scene_revision: int
    width: float


class SceneRenderResult(_SceneRenderResult, total=False):
    frame_error: str
    handed_off: str
    path: str
    png: str
    progress: float
    renderer_note: str
    source: Literal["recording"]
    warnings: List[str]


class _SceneSetResult(TypedDict):
    camera: SceneSetResultCamera
    devices: Dict[str, SceneSetResultDevicesValue]
    duration_ms: Optional[int]
    ease: Optional[str]
    layout: str
    layouts: List[str]
    members: List[str]
    positions: Dict[str, SceneSetResultPositionsValue]
    revision: int
    views: List[str]


class SceneSetResult(_SceneSetResult, total=False):
    arranged: List[SceneSetResultArrangedItem]
    arranged_error: str
    fold: Dict[str, Any]
    fold_error: str


class SceneSetResultArrangedItem(TypedDict):
    device: str
    size_mm: List[float]
    x_mm: float
    yaw: float
    z_mm: float


class SceneSetResultCamera(TypedDict):
    f_number: Optional[float]
    focus: Union[str, float, Dict[str, Any]]
    lens_mm: float
    one_to_one: float
    pan_x: float
    pan_y: float
    pitch: float
    yaw: float
    zoom: float


class _SceneSetResultDevicesValue(TypedDict):
    flip: bool
    spin: float


class SceneSetResultDevicesValue(_SceneSetResultDevicesValue, total=False):
    hinge: float


class SceneSetResultPositionsValue(TypedDict):
    x_mm: float
    z_mm: float


class _ScreenAwakeResult(TypedDict):
    on: bool


class ScreenAwakeResult(_ScreenAwakeResult, total=False):
    backend_used: Literal["native", "stock"]
    changed: bool
    commands: List[str]
    fallback_reason: str
    note: str
    prior: Optional[Dict[str, Any]]  # None or absent: no value
    restored: List[str]
    screen_timeout_ms: Optional[int]  # None or absent: no value
    stay_on_while_plugged_in: float


class ScreenCompareResult(TypedDict):
    a: str
    b: str
    keep_text: bool
    reasons: List[str]
    same: bool
    score: float
    threshold: float


class _ScreenElement(TypedDict):
    role: str


class ScreenElement(_ScreenElement, total=False):
    checked: bool
    disabled: bool
    id: str
    text: str
    value: str


class _ScreenLockResult(TypedDict):
    backend_used: Literal["native", "stock"]
    commands: List[str]
    lock: Literal["pin", "password", "pattern", "none"]


class ScreenLockResult(_ScreenLockResult, total=False):
    fallback_reason: str


class _ScreenReaderNavResult(TypedDict):
    action: str
    backend_used: Literal["native", "stock"]
    count: int
    focused: Optional[Dict[str, Any]]
    gesture: Optional[str]
    moved: Optional[bool]
    moves: Optional[int]
    reader: Literal["talkback", "voiceover"]
    sent: int
    via: Literal["gesture", "action"]


class ScreenReaderNavResult(_ScreenReaderNavResult, total=False):
    changed: Optional[bool]  # None or absent: no value
    fallback_reason: str
    focus_error: str
    note: str
    visited: List[Dict[str, Any]]


class ScreenResult(TypedDict):
    height: float
    width: float


class ScreenshotCompareResult(TypedDict):
    baseline: str
    baseline_path: str
    profile: VisualProfile
    recorded: bool
    same: bool
    target: ScreenshotCompareResultTarget


class _ScreenshotCompareResult2(TypedDict):
    antialiased: int
    changed_pct: float
    compared: int
    differing: int
    height: float
    masks: List[ScreenshotCompareResult2MasksItem]
    metric: Literal["pixel", "ssim", "delta_e"]
    regions: List[ScreenshotCompareResult2RegionsItem]
    same: bool
    score: float
    width: float


class ScreenshotCompareResult2(_ScreenshotCompareResult2, total=False):
    a: str
    b: str
    baseline: str
    baseline_path: str
    baseline_recorded_unix: int
    diff_path: Optional[str]  # None or absent: no value
    profile: VisualProfile
    recorded: bool
    target: ScreenshotCompareResult2Target
    text_changes: List[ScreenshotCompareResult2TextChangesItem]
    text_changes_total: int


class ScreenshotCompareResult2MasksItem(TypedDict):
    height: float
    width: float
    x: float
    y: float


class _ScreenshotCompareResult2RegionsItem(TypedDict):
    kind: Literal["noise", "content"]
    pixels: float
    rect: ScreenshotCompareResult2RegionsItemRect
    shift: float
    ssim: float


class ScreenshotCompareResult2RegionsItem(_ScreenshotCompareResult2RegionsItem, total=False):
    node: ScreenshotCompareResult2RegionsItemNode


class ScreenshotCompareResult2RegionsItemNode(TypedDict):
    id: str
    identifier: Optional[str]
    label: Optional[str]
    role: str


class ScreenshotCompareResult2RegionsItemRect(TypedDict):
    height: float
    width: float
    x: float
    y: float


class ScreenshotCompareResult2Target(TypedDict):
    height: float
    width: float
    x: float
    y: float


class _ScreenshotCompareResult2TextChangesItem(TypedDict):
    bounds: Bounds
    kind: Literal["changed", "moved", "appeared", "disappeared"]
    text: str


_ScreenshotCompareResult2TextChangesItemOptional = TypedDict("_ScreenshotCompareResult2TextChangesItemOptional", {
    "from": "Bounds",
}, total=False)


class ScreenshotCompareResult2TextChangesItem(_ScreenshotCompareResult2TextChangesItem, _ScreenshotCompareResult2TextChangesItemOptional, total=False):
    was: str


class ScreenshotCompareResultTarget(TypedDict):
    height: float
    width: float
    x: float
    y: float


class _ScreenshotResult(TypedDict):
    height: float
    width: float


class ScreenshotResult(_ScreenshotResult, total=False):
    backend_used: str
    captured_ns: int
    crop: ScreenshotResultCrop
    fallback_reason: str
    format: str
    hash: str
    image_height: float
    image_width: float
    jpeg: str
    path: str
    png: str


class _ScreenshotResultCrop(TypedDict):
    clipped: bool
    pixels: Dict[str, Any]
    requested: Dict[str, Any]
    scale: float
    screen: ScreenshotResultCropScreen
    shown: Dict[str, Any]


class ScreenshotResultCrop(_ScreenshotResultCrop, total=False):
    element: Dict[str, Any]


class ScreenshotResultCropScreen(TypedDict):
    height: float
    width: float


class ScrollResult(TypedDict, total=False):
    elapsed_ms: int
    element: Dict[str, Any]
    found: bool
    moved_swipes: int
    reached_end: bool
    strokes: int
    swipes: int
    target: Dict[str, Any]
    via: str


class SdkCapabilitiesResult(TypedDict):
    backend_used: Literal["native"]
    bundle_id: str
    capabilities: SdkCapabilitiesResultCapabilities
    declared: List[str]
    device: str
    process: str


class SdkCapabilitiesResultCapabilities(TypedDict):
    capabilities: List[SdkCapabilitiesResultCapabilitiesCapabilitiesItem]


class SdkCapabilitiesResultCapabilitiesCapabilitiesItem(TypedDict):
    id: str
    version: float


class SdkEventsResult(TypedDict):
    backend_used: Literal["native"]
    connected: bool
    cursor: Optional[str]
    dropped: int
    events: List[SdkEventsResultEventsItem]


class SdkEventsResultEventsItem(TypedDict):
    bundle_id: str
    event: Dict[str, Any]
    kind: str
    seq: int


class _SdkMatch(TypedDict):
    status: Literal["match", "substitute", "missing", "unknown"]
    xcode: str


class SdkMatch(_SdkMatch, total=False):
    fix: str
    fix_unverified: bool
    installed: List[Dict[str, Any]]
    platform: Optional[str]  # None or absent: no value
    published: bool
    reason: str
    runtime: Optional[str]  # None or absent: no value
    sdk: str
    sdk_build: str
    served_by: str


class SdkRequestResult(TypedDict):
    backend_used: Literal["native"]
    body: Any
    bundle_id: str
    device: str
    kind: str
    process: str


class _SeedResult(TypedDict):
    backend_used: Literal["native", "stock"]
    inserted: SeedResultInserted
    namespace: str
    removed: SeedResultRemoved


class SeedResult(_SeedResult, total=False):
    fallback_reason: str
    notes: List[str]


class SeedResultInserted(TypedDict, total=False):
    calendar: int
    call_log: int
    contacts: int
    sms_inbox: int


class SeedResultRemoved(TypedDict, total=False):
    calendar: int
    call_log: int
    contacts: int
    sms_inbox: int


class SelectResult(TypedDict, total=False):
    backend_used: str
    fallback_reason: str
    hardware_keyboard: str
    warning: str


class SensorResult(TypedDict):
    name: str
    values: List[float]


class SensorResult2(TypedDict):
    sensors: List[str]


class _SessionCloseResult(TypedDict):
    admission: Literal["reuse", "create"]
    clean: bool
    close_reason: str
    device: str
    lease: SessionCloseResultLease
    liveness: SessionCloseResultLiveness
    owner: str
    platform: Literal["android", "ios"]
    receipt: Receipt
    released: bool
    requirement: Requirement
    reset: bool
    session: str
    state: Literal["closed", "failed"]


class SessionCloseResult(_SessionCloseResult, total=False):
    already_closed: bool
    cleared: List[str]
    created: bool
    failed: List[SessionCloseResultFailedItem]
    files_removed: Optional[List[str]]  # None or absent: no value
    installed: List[str]
    label: str
    reset_error: str
    reset_left: ResetLeft
    reset_reason: Literal["no_baseline", "baseline_mismatch", "reset_failed", "reset_incomplete", "device_gone", "remote"]
    system_alert_policy: Dict[str, Any]
    uninstalled: List[str]


class SessionCloseResultFailedItem(TypedDict):
    error: str
    step: str
    target: str


class SessionCloseResultLease(TypedDict):
    owner: str


class _SessionCloseResultLiveness(TypedDict):
    idle_s: int
    one_shot: bool


class SessionCloseResultLiveness(_SessionCloseResultLiveness, total=False):
    heartbeat_s: int
    owner_gone_s: int


class SessionHeartbeatResult(TypedDict):
    session: str


class _SessionOpenResult(TypedDict):
    admission: Literal["reuse", "create"]
    device: str
    lease: SessionOpenResultLease
    liveness: SessionOpenResultLiveness
    owner: str
    platform: Literal["android", "ios"]
    receipt: Receipt
    requirement: Requirement
    session: str
    state: Literal["open"]


class SessionOpenResult(_SessionOpenResult, total=False):
    artifacts: Dict[str, Any]
    created: bool
    installed: List[str]
    label: str
    mcp: SessionOpenResultMcp
    replayed: bool
    system_alert_policy: Dict[str, Any]


class SessionOpenResultLease(TypedDict):
    owner: str


class _SessionOpenResultLiveness(TypedDict):
    idle_s: int
    one_shot: bool


class SessionOpenResultLiveness(_SessionOpenResultLiveness, total=False):
    heartbeat_s: int
    owner_gone_s: int


class _SessionOpenResultMcp(TypedDict):
    url: str


class SessionOpenResultMcp(_SessionOpenResultMcp, total=False):
    token: str
    token_file: str


class _SessionStatusResult(TypedDict):
    device: str
    lease: SessionStatusResultLease
    liveness: SessionStatusResultLiveness
    owner: str
    platform: Literal["android", "ios"]
    receipt: Receipt
    requirement: Requirement
    session: str
    state: Literal["open", "closed", "failed"]


class SessionStatusResult(_SessionStatusResult, total=False):
    admission: Literal["reuse", "create"]
    clean: bool
    cleared: List[str]
    close_reason: str
    failed: List[SessionStatusResultFailedItem]
    files_removed: Optional[List[str]]  # None or absent: no value
    label: str
    released: bool
    reset: bool
    reset_error: str
    reset_left: ResetLeft
    reset_reason: Literal["no_baseline", "baseline_mismatch", "reset_failed", "reset_incomplete", "device_gone", "remote"]
    system_alert_policy: Dict[str, Any]
    uninstalled: List[str]


class SessionStatusResult2(TypedDict):
    state: Literal["opening"]


class SessionStatusResultFailedItem(TypedDict):
    error: str
    step: str
    target: str


class SessionStatusResultLease(TypedDict):
    owner: str


class _SessionStatusResultLiveness(TypedDict):
    idle_s: int
    one_shot: bool


class SessionStatusResultLiveness(_SessionStatusResultLiveness, total=False):
    heartbeat_s: int
    owner_gone_s: int


class _SessionTokenResult(TypedDict):
    device: str
    dropped: List[str]
    mcp: SessionTokenResultMcp
    session: str
    tools: List[str]


class SessionTokenResult(_SessionTokenResult, total=False):
    ttl_s: int


class _SessionTokenResultMcp(TypedDict):
    token_file: str
    url: str


class SessionTokenResultMcp(_SessionTokenResultMcp, total=False):
    token: str


class _SessionWatchResult(TypedDict):
    cursor: str
    events: List[SessionWatchResultEventsItem]


class SessionWatchResult(_SessionWatchResult, total=False):
    missed_possible: bool
    more: bool


class _SessionWatchResultEventsItem(TypedDict):
    at_ms: int
    device: str
    event: Literal["opened", "closed", "lapsed", "device_lost", "recovered"]
    owner: str
    platform: Literal["android", "ios"]
    session: str


class SessionWatchResultEventsItem(_SessionWatchResultEventsItem, total=False):
    clean: bool
    label: str
    reason: str
    reset_reason: str


class SessionsResult(TypedDict):
    sessions: List[SessionsResultSessionsItem]


class _SessionsResultSessionsItem(TypedDict):
    device: str
    lease: SessionsResultSessionsItemLease
    liveness: SessionsResultSessionsItemLiveness
    owner: str
    platform: Literal["android", "ios"]
    receipt: Receipt
    requirement: Requirement
    session: str
    state: Literal["open", "closed", "failed"]


class SessionsResultSessionsItem(_SessionsResultSessionsItem, total=False):
    admission: Literal["reuse", "create"]
    clean: bool
    cleared: List[str]
    close_reason: str
    failed: List[SessionsResultSessionsItemFailedItem]
    files_removed: Optional[List[str]]  # None or absent: no value
    label: str
    released: bool
    reset: bool
    reset_error: str
    reset_left: ResetLeft
    reset_reason: Literal["no_baseline", "baseline_mismatch", "reset_failed", "reset_incomplete", "device_gone", "remote"]
    system_alert_policy: Dict[str, Any]
    uninstalled: List[str]


class SessionsResultSessionsItemFailedItem(TypedDict):
    error: str
    step: str
    target: str


class SessionsResultSessionsItemLease(TypedDict):
    owner: str


class _SessionsResultSessionsItemLiveness(TypedDict):
    idle_s: int
    one_shot: bool


class SessionsResultSessionsItemLiveness(_SessionsResultSessionsItemLiveness, total=False):
    heartbeat_s: int
    owner_gone_s: int


class _SetUiStateResult(TypedDict):
    changed: int
    fields: List[SetUiStateResultFieldsItem]
    set: bool
    waited_ms: int


class SetUiStateResult(_SetUiStateResult, total=False):
    backend_used: Literal["native", "stock"]
    fallback_reason: str


class _SetUiStateResultFieldsItem(TypedDict):
    changed: bool
    kind: Optional[Literal["text", "switch", "wheel", "menu"]]
    ok: bool
    selector: Dict[str, Any]
    verified: Optional[bool]


class SetUiStateResultFieldsItem(_SetUiStateResultFieldsItem, total=False):
    error: str
    normalized: bool
    not_attempted: bool
    observed: str


class _SetpropResult(TypedDict):
    backend_used: Literal["native", "stock"]
    commands: List[str]
    key: str
    prior: Optional[str]
    value: str


class SetpropResult(_SetpropResult, total=False):
    fallback_reason: str


class _SettingsResult(TypedDict):
    namespace: Literal["system", "secure", "global"]


class SettingsResult(_SettingsResult, total=False):
    count: int
    deleted: Optional[bool]  # None or absent: no value
    key: str
    settings: Dict[str, Optional[str]]
    user: Union[int, Literal["current"]]
    value: Optional[str]  # None or absent: no value


class _SettleResult(TypedDict):
    settle_s: float


class SettleResult(_SettleResult, total=False):
    backend_used: Literal["native", "stock"]
    background_cpu_pct: Optional[float]  # None or absent: no value
    background_cpu_s: float
    cpu_pct: Optional[float]  # None or absent: no value
    cpu_s: float
    fallback_reason: str
    foreground_cpu_pct: Optional[float]  # None or absent: no value
    procs: int
    ui_error: str
    ui_ready: bool
    ui_s: float


class _ShakeResult(TypedDict):
    backend_used: Literal["native", "stock"]


class ShakeResult(_ShakeResult, total=False):
    fallback_reason: str


class _Shape(TypedDict):
    down_kbps: int
    latency_ms: int
    loss_pct: float
    offline: bool
    port_base: int
    port_count: int
    rules: List[ShapeRulesItem]
    up_kbps: int


class Shape(_Shape, total=False):
    bundle_id: str


class ShapeRulesItem(TypedDict):
    down_kbps: Optional[int]
    latency_ms: Optional[int]
    loss_pct: Optional[float]
    offline: Optional[bool]
    pattern: str
    up_kbps: Optional[int]


class ShareSheetResult(TypedDict, total=False):
    backend_used: Literal["native", "stock"]
    choices: List[str]
    closed: bool
    collapsed: bool
    fallback_reason: str
    kind: Literal["android_intentresolver", "android_legacy", "ios_activity_view_controller"]
    selected: Dict[str, Any]
    targets: List[ShareSheetResultTargetsItem]


class _ShareSheetResultTargetsItem(TypedDict):
    bounds: Bounds
    kind: Literal["app", "direct", "action"]
    label: str
    title: str


class ShareSheetResultTargetsItem(_ShareSheetResultTargetsItem, total=False):
    app_id: str
    position: Dict[str, Any]
    suggested: bool


class ShutdownAllResult(TypedDict):
    devices: List[ShutdownAllResultDevicesItem]
    failed: int
    left: int
    ok: bool
    stopped: int
    stopping: int
    within_s: int


class _ShutdownAllResultDevicesItem(TypedDict):
    name: str
    platform: Literal["android", "ios"]
    state: Literal["stopped", "left", "stopping", "failed"]
    udid: str


class ShutdownAllResultDevicesItem(_ShutdownAllResultDevicesItem, total=False):
    error: str
    ms: int
    reason: str
    sync_error: str
    synced: bool
    writing: bool


class ShutdownResult(TypedDict, total=False):
    already: bool
    backend_used: str
    fallback_reason: str
    killed: int
    swept: int
    sync_error: str
    synced: bool


class _SignpostsResult(TypedDict):
    device: str
    on: bool
    platform: str


class SignpostsResult(_SignpostsResult, total=False):
    backend_used: str
    dropped: Dict[str, Any]
    duration_ms: int
    events: int
    fallback_reason: str
    filters: Dict[str, Any]
    intervals: int
    kinds: List[Dict[str, Any]]
    limits: List[str]
    lines: int
    listed: List[Dict[str, Any]]
    long_lines: int
    open: Union[int, List[Dict[str, Any]]]
    predicate: str
    record: Optional[str]  # None or absent: no value
    series: SignpostsResultSeries
    signposts: int
    started_ms: int
    stream_ended: bool
    trace_file: Optional[str]  # None or absent: no value
    unpaired_ends: int
    via: str


class SignpostsResultSeries(TypedDict):
    error: Optional[str]
    refused: int
    written: int


class SiriResult(TypedDict):
    backend_used: Literal["native"]


class _SmsResult(TypedDict):
    messages_started: bool


class SmsResult(_SmsResult, total=False):
    messages_note: str
    messages_unchecked: str


class _StandInsResult(TypedDict):
    backend_used: Literal["native", "stock"]
    stand_ins: List[StandInsResultStandInsItem]


class StandInsResult(_StandInsResult, total=False):
    fallback_reason: str


class StandInsResultStandInsItem(TypedDict):
    app: str
    at: str
    evidence: str
    feature: str
    instead: str


class _StartupTimeResult(TypedDict):
    kind: str
    max_ms: float
    median_ms: float
    method: str
    min_ms: float
    p90_ms: float
    runs: int
    samples_ms: List[float]


class StartupTimeResult(_StartupTimeResult, total=False):
    activity: str
    compiled: str
    discarded: List[str]
    fully_drawn: StartupTimeResultFullyDrawn
    os_transition_median_ms: float


class StartupTimeResultFullyDrawn(TypedDict):
    median_ms: Optional[float]
    missing: int
    p90_ms: Optional[float]
    samples_ms: List[Optional[int]]


class _StatusBarResult(TypedDict):
    backend_used: Literal["native", "stock"]


class StatusBarResult(_StatusBarResult, total=False):
    fallback_reason: str


class _StatusBarResult2(TypedDict):
    overridden: bool
    overrides: Optional[Dict[str, Any]]


class StatusBarResult2(_StatusBarResult2, total=False):
    backend_used: Literal["native", "stock"]
    fallback_reason: str


class _StorageItem(TypedDict):
    id: str
    in_use: Optional[bool]
    kept: bool
    kind: Optional[Literal["device", "image", "runtime", "snapshot", "recording", "cache"]]
    name: str
    platform: Optional[Literal["android", "ios"]]
    source: str


class StorageItem(_StorageItem, total=False):
    action: Literal["delete", "remove_stub", "recording_delete", "tooling_cleanup"]
    broken: str
    bytes: int
    created_by: str
    depends_on: str
    depends_on_installed: bool
    home: str
    in_use_by: List[str]
    last_used_from: Literal["inventory", "mtime", "simee"]
    last_used_unix: int
    linked: List[str]
    path: str
    private_bytes: int
    protected: str
    reclaimable: bool
    used_by: List[str]


class StorageMarkResult(TypedDict):
    changed: bool
    marks: Dict[str, StorageMarkResultMarksValue]
    path: str


class StorageMarkResultMarksValue(TypedDict, total=False):
    created_by: str
    kept: bool


class _StorageResult(TypedDict):
    items: List[StorageItem]
    note: str
    notes: List[str]
    now_unix: int
    private_bytes: int
    suggestions: List[StorageResultSuggestionsItem]
    totals: Dict[str, StorageResultTotalsValue]


class StorageResult(_StorageResult, total=False):
    bytes: int
    reclaimable_bytes: int
    runtime_advice: List[StorageResultRuntimeAdviceItem]
    sizes: bool


class _StorageResultRuntimeAdviceItem(TypedDict):
    estimate: bool
    how: str
    ids: List[str]
    kind: str
    title: str


class StorageResultRuntimeAdviceItem(_StorageResultRuntimeAdviceItem, total=False):
    bytes: int
    mounted_bytes: int
    overlaps: str


class StorageResultSuggestionsItem(TypedDict):
    bytes: int
    count: int
    rule: Dict[str, Any]
    title: str


class _StorageResultTotalsValue(TypedDict):
    count: int
    private_bytes: int


class StorageResultTotalsValue(_StorageResultTotalsValue, total=False):
    bytes: int
    reclaimable_bytes: int


class Store(TypedDict):
    bundle_id: str
    id: str
    kind: str
    name: str
    platform: str


class _StreamStartResult(TypedDict):
    bitrate: int
    device: str
    fps: float
    lease_ttl_s: int
    max_size: Optional[float]
    shared: bool
    stream_id: str
    whip_resource: str


class StreamStartResult(_StreamStartResult, total=False):
    bitrate_note: str
    display: str
    input: bool
    input_note: str
    reason: str
    screen_note: str
    whep_url: str


class _StreamStatusResult(TypedDict):
    device: str
    input: bool
    lease_expires_in_s: float
    lease_ttl_s: int
    name: str
    platform: str
    stages: List[StreamStatusResultStagesItem]
    state: Literal["starting", "running", "ended"]
    stats: StreamStatusResultStats
    stream_id: str
    whip_resource: Optional[str]
    whip_url: str


class StreamStatusResult(_StreamStatusResult, total=False):
    input_note: str
    level_note: str
    reason: str


class StreamStatusResultStagesItem(TypedDict):
    ms: float
    stage: str


class _StreamStatusResultStats(TypedDict):
    bitrate_bps: Optional[float]
    bitrate_estimate_bps: Optional[int]
    bytes: int
    encoded: int
    fir: int
    fps: Optional[float]
    heartbeats: int
    input_errors: int
    input_events: int
    keyframes: int
    pli: int
    sent: int


class StreamStatusResultStats(_StreamStatusResultStats, total=False):
    last_input_error: str


class _StreamStopResult(TypedDict):
    deleted: bool
    device: str
    input: bool
    lease_expires_in_s: float
    lease_ttl_s: int
    name: str
    platform: str
    stages: List[StreamStopResultStagesItem]
    state: Literal["starting", "running", "ended"]
    stats: StreamStopResultStats
    stream_id: str
    whip_resource: Optional[str]
    whip_url: str


class StreamStopResult(_StreamStopResult, total=False):
    delete_error: str
    input_note: str
    level_note: str
    reason: str


class StreamStopResultStagesItem(TypedDict):
    ms: float
    stage: str


class _StreamStopResultStats(TypedDict):
    bitrate_bps: Optional[float]
    bitrate_estimate_bps: Optional[int]
    bytes: int
    encoded: int
    fir: int
    fps: Optional[float]
    heartbeats: int
    input_errors: int
    input_events: int
    keyframes: int
    pli: int
    sent: int


class StreamStopResultStats(_StreamStopResultStats, total=False):
    last_input_error: str


class _StreamsResultItem(TypedDict):
    device: str
    input: bool
    lease_expires_in_s: float
    lease_ttl_s: int
    name: str
    platform: str
    stages: List[StreamsResultItemStagesItem]
    state: Literal["starting", "running", "ended"]
    stats: StreamsResultItemStats
    stream_id: str
    whip_resource: Optional[str]
    whip_url: str


class StreamsResultItem(_StreamsResultItem, total=False):
    input_note: str
    level_note: str
    reason: str


class StreamsResultItemStagesItem(TypedDict):
    ms: float
    stage: str


class _StreamsResultItemStats(TypedDict):
    bitrate_bps: Optional[float]
    bitrate_estimate_bps: Optional[int]
    bytes: int
    encoded: int
    fir: int
    fps: Optional[float]
    heartbeats: int
    input_errors: int
    input_events: int
    keyframes: int
    pli: int
    sent: int


class StreamsResultItemStats(_StreamsResultItemStats, total=False):
    last_input_error: str


class SwipeResult(TypedDict, total=False):
    backend_used: str
    elapsed_ms: int
    element: Dict[str, Any]
    fallback_reason: str
    found: bool
    moved_swipes: int
    reached_end: bool
    swipes: int
    target: Dict[str, Any]


class SystemAlertPolicyResult(TypedDict):
    match: List[SystemAlertPolicyResultMatchItem]
    mode: Literal["off", "report", "allow", "deny", "allow_once"]


class SystemAlertPolicyResultMatchItem(TypedDict, total=False):
    button: str
    leave: bool
    text_contains: str


class _SystemAlertResult(TypedDict):
    alert: Optional[SystemAlertResultAlert]
    backend_used: Literal["native", "stock"]


class SystemAlertResult(_SystemAlertResult, total=False):
    fallback_reason: str
    pressed: SystemAlertResultPressed
    via: str


class _SystemAlertResultAlert(TypedDict):
    buttons: List[SystemAlertResultAlertButtonsItem]
    kind: Literal["anr", "crash", "permission", "location", "paste", "chooser", "other"]
    message: Optional[str]
    system_process: bool
    title: Optional[str]
    window: Optional[int]


class SystemAlertResultAlert(_SystemAlertResultAlert, total=False):
    process: str


class _SystemAlertResultAlertButtonsItem(TypedDict):
    bounds: Optional[Bounds]
    key: str
    kind: Literal["allow", "allow_once", "deny", "other"]
    label: Optional[str]
    window: int


class SystemAlertResultAlertButtonsItem(_SystemAlertResultAlertButtonsItem, total=False):
    id: str


class _SystemAlertResultPressed(TypedDict):
    bounds: Optional[Bounds]
    key: str
    kind: str
    label: Optional[str]
    window: int


class SystemAlertResultPressed(_SystemAlertResultPressed, total=False):
    id: str


class SystemResult(TypedDict):
    animation_scale: Optional[float]
    animation_scales: SystemResultAnimationScales
    brightness: Optional[float]
    brightness_auto: Optional[bool]
    commands: List[str]
    dnd: Optional[Literal["off", "priority", "alarms", "none"]]
    screen_timeout_ms: Optional[int]


class SystemResultAnimationScales(TypedDict):
    animator: Optional[float]
    transition: Optional[float]
    window: Optional[float]


class TapResult(TypedDict, total=False):
    after_launch: Dict[str, Any]
    backend_used: str
    checked: bool
    fallback_reason: str
    screen_reader: Dict[str, Any]
    skipped: Literal["already-checked"]
    target: Dict[str, Any]


class _TasksResult(TypedDict):
    backend_used: Literal["native", "stock"]
    count: int
    resumed_task: Optional[int]
    tasks: List[TasksResultTasksItem]


class TasksResult(_TasksResult, total=False):
    fallback_reason: str


class TasksResultTasksItem(TypedDict):
    activities: List[TasksResultTasksItemActivitiesItem]
    affinity: Optional[str]
    bounds: Optional[TasksResultTasksItemBounds]
    id: int
    mode: Optional[str]
    package: Optional[str]
    resumed: bool
    root_activity: Optional[str]
    top_activity: Optional[str]
    user: Optional[int]


class TasksResultTasksItemActivitiesItem(TypedDict):
    component: str
    index: int


class TasksResultTasksItemBounds(TypedDict):
    bottom: float
    left: float
    right: float
    top: float


class TerminateResult(TypedDict, total=False):
    already: bool
    backend_used: str
    fallback_reason: str
    unparked: bool
    warning: str


class _ThumbnailResult(TypedDict):
    captured_ms: Optional[int]
    device: str
    label: str
    platform: str
    refreshed: bool
    running: bool


class ThumbnailResult(_ThumbnailResult, total=False):
    age_ms: int
    height: float
    path: str
    png: str
    refresh_error: str
    width: float


class _ToolingApplyResult(TypedDict):
    done: int
    method: str
    needs_confirmation: bool
    platform: Literal["android"]
    results: List[Dict[str, Any]]


class ToolingApplyResult(_ToolingApplyResult, total=False):
    note: str
    note_emulator: str
    policy_note: str


class _ToolingCheckResult(TypedDict):
    checked_at: int
    items: List[ToolingCheckResultItemsItem]
    platform: Literal["android"]
    stale: bool
    updates: int


class ToolingCheckResult(_ToolingCheckResult, total=False):
    apple: Dict[str, Any]
    channel: str
    errors: List[str]
    host: str
    manifests: List[ToolingCheckResultManifestsItem]
    note: str
    offline: bool
    stale_reason: str


class _ToolingCheckResultItemsItem(TypedDict):
    channel: str
    channel_from: Literal["install", "setting"]
    id: str
    installed: Optional[str]
    kind: Literal["system_image", "platform_tools", "renderer"]
    pinned: bool
    status: Literal["up_to_date", "update", "ahead", "unknown"]


class ToolingCheckResultItemsItem(_ToolingCheckResultItemsItem, total=False):
    installed_by: Literal["simee", "sdkmanager"]
    license: str
    newest: ToolingCheckResultItemsItemNewest
    note: str
    reason: str


class ToolingCheckResultItemsItemNewest(TypedDict):
    archive_bytes: int
    channel: str
    revision: str


class ToolingCheckResultManifestsItem(TypedDict):
    age_secs: Optional[int]
    url: str


class _ToolingCleanupResult(TypedDict):
    avd_home_warnings: List[str]
    avd_homes: List[Dict[str, Any]]
    candidates: List[ToolingCleanupResultCandidatesItem]
    compactable_bytes: int
    device_bytes: int
    dry_run: bool
    kept: List[ToolingCleanupResultKeptItem]
    method: str
    plan_token: str
    platform: Literal["android"]
    reclaimable_bytes: int


class ToolingCleanupResult(_ToolingCleanupResult, total=False):
    already_done: int
    done: int
    executed: bool
    freed_bytes: int
    needs_confirmation: bool
    new_since_plan: List[str]
    next: str
    note: str
    policy_note: str
    results: List[ToolingCleanupResultResultsItem]
    status: Literal["replanned"]


class _ToolingCleanupResultCandidatesItem(TypedDict):
    device: bool
    id: str
    kind: Literal["system_image", "renderer", "golden", "orphan_avd_dir", "avd", "staged", "previous", "partial_download"]
    path: str
    policy_id: str
    reason: str
    step: Literal["compact", "delete"]


class ToolingCleanupResultCandidatesItem(_ToolingCleanupResultCandidatesItem, total=False):
    bytes: int
    home: str
    last_used_unix: int


class ToolingCleanupResultKeptItem(TypedDict):
    id: str
    kind: str
    path: str
    why: str


class _ToolingCleanupResultResultsItem(TypedDict):
    id: str
    kind: str
    path: str
    status: str
    step: str


class ToolingCleanupResultResultsItem(_ToolingCleanupResultResultsItem, total=False):
    freed_bytes: int
    reason: str


class _ToolingImagesResult(TypedDict):
    action: Literal["list", "install", "remove"]
    method: Literal["tooling_images"]
    platform: Literal["android"]


class ToolingImagesResult(_ToolingImagesResult, total=False):
    abi: str
    done: int
    dry_run: bool
    executed: bool
    freed_bytes: int
    from_project: bool
    images: List[ToolingImagesResultImagesItem]
    license_note: str
    needs_confirmation: bool
    needs_license: bool
    next: str
    note: str
    plan_token: str
    policy_note: str
    project: ToolingImagesResultProject
    project_error: str
    results: List[ToolingImagesResultResultsItem]
    status: Literal["replanned"]


class _ToolingImagesResultImagesItem(TypedDict):
    abi: Optional[str]
    api: Optional[str]
    in_use: Optional[bool]
    name: Optional[str]
    package: str
    tag: Optional[str]
    used_by: List[str]


class ToolingImagesResultImagesItem(_ToolingImagesResultImagesItem, total=False):
    bytes: int
    path: str
    revision: Optional[str]  # None or absent: no value


class ToolingImagesResultProject(TypedDict):
    file: str
    images: List[ToolingImagesResultProjectImagesItem]


class _ToolingImagesResultProjectImagesItem(TypedDict):
    name: str


class ToolingImagesResultProjectImagesItem(_ToolingImagesResultProjectImagesItem, total=False):
    error: str
    installed: bool
    package: str


class _ToolingImagesResultResultsItem(TypedDict):
    id: str
    image: str
    status: str


class ToolingImagesResultResultsItem(_ToolingImagesResultResultsItem, total=False):
    bytes: int
    freed_bytes: int
    path: str
    reason: str


class _ToolingInstallResult(TypedDict):
    done: int
    method: str
    needs_confirmation: bool
    platform: Literal["android"]
    results: List[Dict[str, Any]]


class ToolingInstallResult(_ToolingInstallResult, total=False):
    note: str
    policy_note: str


class _ToolingInventoryResult(TypedDict):
    avd_home_warnings: List[str]
    avd_homes: List[ToolingInventoryResultAvdHomesItem]
    items: List[ToolingInventoryResultItemsItem]
    platform: Literal["android"]
    renderer_lib64: Optional[str]
    renderer_override_error: Optional[str]
    renderer_source: Optional[ToolingInventoryResultRendererSource]
    running: List[ToolingInventoryResultRunningItem]
    sdk_root: Optional[str]
    totals: Dict[str, ToolingInventoryResultTotalsValue]


class ToolingInventoryResult(_ToolingInventoryResult, total=False):
    apple: Dict[str, Any]
    bytes: int
    note: str


class ToolingInventoryResultAvdHomesItem(TypedDict):
    exists: bool
    path: str
    sources: List[str]


class _ToolingInventoryResultItemsItem(TypedDict):
    id: str
    in_use: Optional[bool]
    in_use_by: List[str]
    kind: Literal["system_image", "renderer", "ffmpeg", "sdk_emulator", "platform_tools", "downloads", "avd", "orphan_avd_dir", "golden"]
    managed: bool
    path: str
    referenced_by: List[Dict[str, Any]]


class ToolingInventoryResultItemsItem(_ToolingInventoryResultItemsItem, total=False):
    bytes: int
    empty: bool
    encoders: ToolingInventoryResultItemsItemEncoders
    entries: int
    found: bool
    home: str
    image: Optional[str]  # None or absent: no value
    image_installed: Optional[bool]  # None or absent: no value
    installed_by: Literal["simee", "sdkmanager"]
    last_used_unix: int
    loaded: bool
    note: str
    origin: Literal["env", "path"]
    partial: List[str]
    revision: str
    staged: List[str]
    usable: bool


ToolingInventoryResultItemsItemEncoders = TypedDict("ToolingInventoryResultItemsItemEncoders", {
    "audio": "Optional[str]",
    "libvpx-vp9": "bool",
})


class ToolingInventoryResultRendererSource(TypedDict):
    fork_pin: Optional[str]
    installed: ToolingInventoryResultRendererSourceInstalled
    preference: Literal["prebuilt", "fork"]
    reason: Optional[str]
    selected: Optional[Literal["prebuilt", "fork", "override"]]
    skipped: List[str]


class ToolingInventoryResultRendererSourceInstalled(TypedDict):
    fork: List[str]
    prebuilt: bool


class ToolingInventoryResultRunningItem(TypedDict):
    avd: str
    emulator: Literal["simee", "stock"]
    pid: int
    serial: str


class _ToolingInventoryResultTotalsValue(TypedDict):
    count: int


class ToolingInventoryResultTotalsValue(_ToolingInventoryResultTotalsValue, total=False):
    bytes: int


class _ToolingPinResult(TypedDict):
    pins: List[str]


class ToolingPinResult(_ToolingPinResult, total=False):
    changed: bool
    item: str
    pinned: bool


class _ToolingPolicyResult(TypedDict):
    effective: ToolingPolicyResultEffective
    lock: ToolingPolicyResultLock
    pins: List[str]
    policy: ToolingPolicyResultPolicy
    state_file: str


class ToolingPolicyResult(_ToolingPolicyResult, total=False):
    note: str
    notes: List[str]
    state_error: str
    window_error: str


class ToolingPolicyResultEffective(TypedDict):
    apply: str
    delete: str
    download: str


class _ToolingPolicyResultLock(TypedDict):
    exists: bool
    packages: Optional[int]
    path: str


class ToolingPolicyResultLock(_ToolingPolicyResultLock, total=False):
    drift: List[ToolingPolicyResultLockDriftItem]
    error: str


class ToolingPolicyResultLockDriftItem(TypedDict):
    id: str
    installed: Optional[str]
    kind: Literal["missing", "different", "unknown"]
    locked: str


class ToolingPolicyResultPolicy(TypedDict):
    apply: Literal["ask", "auto", "never"]
    delete: Literal["ask", "auto", "never"]
    download: Literal["ask", "auto", "never"]
    window: Optional[str]


class _ToolingRollbackResult(TypedDict):
    done: int
    method: str
    needs_confirmation: bool
    platform: Literal["android"]
    results: List[Dict[str, Any]]


class ToolingRollbackResult(_ToolingRollbackResult, total=False):
    note: str
    note_emulator: str
    policy_note: str


class _ToolingSdkResult(TypedDict):
    sdk_root: Optional[str]
    setting: Optional[ToolingSdkResultSetting]
    source: str
    state_file: str
    warnings: List[str]


class ToolingSdkResult(_ToolingSdkResult, total=False):
    changed: bool
    note: str
    unreadable: str


class ToolingSdkResultSetting(TypedDict):
    exists: bool
    path: str


class _ToolingSetupPlanResult(TypedDict):
    notes: List[str]
    plan_token: str
    platform: Literal["ios", "android"]
    steps: List[ToolingSetupPlanResultStepsItem]


class ToolingSetupPlanResult(_ToolingSetupPlanResult, total=False):
    blocked: str
    consent: str
    detected: ToolingSetupPlanResultDetected
    host: ToolingSetupPlanResultHost
    licenses: List[ToolingSetupPlanResultLicensesItem]
    next: str
    note: str
    prompts: int
    scoped_by: Literal["os", "SIMEE_APPLE_OSES"]
    scoped_to: List[Literal["ios", "tvos", "watchos", "visionos"]]
    target: Optional[ToolingSetupPlanResultTarget]  # None or absent: no value
    whpx: Optional[ToolingSetupPlanResultWhpx]  # None or absent: no value


class _ToolingSetupPlanResultDetected(TypedDict):
    helpers: List[ToolingSetupPlanResultDetectedHelpersItem]
    homebrew_ask: bool
    xcode_select: Optional[str]
    xcodes: List[Dict[str, Any]]


class ToolingSetupPlanResultDetected(_ToolingSetupPlanResultDetected, total=False):
    can_sudo: Optional[bool]  # None or absent: no value


ToolingSetupPlanResultDetectedHelpersItem = TypedDict("ToolingSetupPlanResultDetectedHelpersItem", {
    "for": "str",
    "found": "bool",
    "name": "str",
    "path": "Optional[str]",
    "version": "Optional[str]",
})


class ToolingSetupPlanResultHost(TypedDict):
    abi: str
    arch: str
    os: str


class ToolingSetupPlanResultLicensesItem(TypedDict):
    covers: str
    license_id: Optional[str]
    name: str
    step: str


class _ToolingSetupPlanResultStepsItem(TypedDict):
    id: str
    what: str


class ToolingSetupPlanResultStepsItem(_ToolingSetupPlanResultStepsItem, total=False):
    accepts: Optional[str]  # None or absent: no value
    action: Dict[str, Any]
    command: str
    download: ToolingSetupPlanResultStepsItemDownload
    elevated: bool
    installs: List[str]
    sudo: bool


class ToolingSetupPlanResultStepsItemDownload(TypedDict):
    file: str
    requires_macos: Optional[str]
    url: str


class ToolingSetupPlanResultTarget(TypedDict):
    app: str
    installed: bool
    why: str


class ToolingSetupPlanResultWhpx(TypedDict):
    reason: str
    state: Literal["enabled", "restart_pending", "feature_off", "firmware_off"]


class _ToolingSetupResult(TypedDict):
    executed: bool
    plan_token: str
    platform: Literal["ios", "android"]


class ToolingSetupResult(_ToolingSetupResult, total=False):
    blocked: str
    complete: bool
    detected: Dict[str, Any]
    done: int
    licenses: List[Dict[str, Any]]
    licenses_accepted: List[ToolingSetupResultLicensesAcceptedItem]
    log: str
    needs_admin: ToolingSetupResultNeedsAdmin
    needs_download: ToolingSetupResultNeedsDownload
    next: str
    note: str
    notes: List[str]
    results: List[ToolingSetupResultResultsItem]
    scoped_by: Literal["os", "SIMEE_APPLE_OSES"]
    scoped_to: List[Literal["ios", "tvos", "watchos", "visionos"]]
    status: Literal["replanned", "complete", "needs_restart", "needs_license", "needs_admin", "needs_download", "declined", "failed", "cancelled"]
    steps: List[Dict[str, Any]]
    stopped: str
    target: Optional[Dict[str, Any]]  # None or absent: no value


class ToolingSetupResultLicensesAcceptedItem(TypedDict):
    accepted_at: int
    build: Optional[str]
    license_id: Optional[str]
    name: str
    version: Optional[str]
    xcode: str


class ToolingSetupResultNeedsAdmin(TypedDict):
    copy: Optional[str]
    license: ToolingSetupResultNeedsAdminLicense
    read: Optional[str]
    run: Optional[str]
    script: Optional[str]
    xcode: str


class ToolingSetupResultNeedsAdminLicense(TypedDict):
    license_id: Optional[str]
    name: str


class ToolingSetupResultNeedsDownload(TypedDict):
    action: Literal["install"]
    file: str
    folder: str
    next: str
    opened_browser: bool
    reason: Literal["no_browser", "downloads_unreadable", "expanded_app", "downloading", "waiting"]
    status: Literal["needs_download"]
    url: str
    version: str


class _ToolingSetupResultResultsItem(TypedDict):
    status: Literal["done", "already_done", "needs_terminal", "needs_sign_in", "needs_restart", "needs_license", "needs_admin", "needs_download", "declined", "failed", "cancelled", "not_run"]


class ToolingSetupResultResultsItem(_ToolingSetupResultResultsItem, total=False):
    command: str
    exit: str
    id: str
    note: str
    output_tail: str
    reason: str
    what: str


class _ToolingStageResult(TypedDict):
    done: int
    method: str
    needs_confirmation: bool
    platform: Literal["android"]
    results: List[Dict[str, Any]]


class ToolingStageResult(_ToolingStageResult, total=False):
    note: str
    note_emulator: str
    policy_note: str
    scoped_by: Literal["os", "SIMEE_APPLE_OSES"]
    scoped_to: List[Literal["ios", "tvos", "watchos", "visionos"]]


class _ToolingXcodeResult(TypedDict):
    in_use: Union[ToolingXcodeResultInUse, ToolingXcodeResultInUse2]
    installed: List[ToolingXcodeResultInstalledItem]
    pin: Optional[ToolingXcodeResultPin]
    state_file: str


class ToolingXcodeResult(_ToolingXcodeResult, total=False):
    changed: bool
    note: str


class _ToolingXcodeResult2(TypedDict):
    installed: List[ToolingXcodeResult2InstalledItem]
    limit: int
    source: str


class ToolingXcodeResult2(_ToolingXcodeResult2, total=False):
    available: List[ToolingXcodeResult2AvailableItem]
    available_error: str
    origin: str
    unreadable_pins: List[str]


class ToolingXcodeResult2AvailableItem(TypedDict):
    build: str
    date: Optional[str]
    download: Optional[str]
    installed: bool
    name: str
    prerelease: bool
    requires_macos: Optional[str]
    version: str


class ToolingXcodeResult2InstalledItem(TypedDict):
    app: Optional[str]
    blocked_by: List[ToolingXcodeResult2InstalledItemBlockedByItem]
    dir: str
    in_use: bool
    removable: bool
    version: Optional[str]


class ToolingXcodeResult2InstalledItemBlockedByItem(TypedDict):
    reason: str
    why: str


class _ToolingXcodeResult3(TypedDict):
    app: str
    removed: bool
    version: Optional[str]


class ToolingXcodeResult3(_ToolingXcodeResult3, total=False):
    dry_run: bool
    trashed_to: str


class ToolingXcodeResult4(TypedDict):
    accept_flag: Literal["--accept-license"]
    app: str
    build: Optional[str]
    can_sudo: Optional[bool]
    first_launch_done: Optional[bool]
    license: ToolingXcodeResult4License
    needs_root: Optional[bool]
    next: str
    prepare: Literal["plan"]
    script: Optional[str]
    steps: List[Dict[str, Any]]
    version: Optional[str]
    why: str


class ToolingXcodeResult4License(TypedDict):
    accepted: Optional[bool]
    license_id: Optional[str]
    name: str
    text: str


class _ToolingXcodeResult5(TypedDict):
    action: Literal["install"]
    app: str
    first_launch_done: Optional[bool]
    license_accepted: Optional[bool]
    needs_root: Optional[bool]
    next: str
    status: Literal["installed", "already_installed"]
    version: str


class ToolingXcodeResult5(_ToolingXcodeResult5, total=False):
    backend_used: Literal["native", "stock"]
    build: str
    digest_file: str
    fallback_reason: str
    installed_by: Literal["xcodes", "mas"]
    leftover: str
    note: str
    opened_browser: bool
    pin_error: str
    pinned: bool
    release_checked: bool
    sha256: str
    signature: ToolingXcodeResult5Signature
    simee_pin: Optional[str]  # None or absent: no value
    url: str
    xip: str
    xip_bytes: int


class ToolingXcodeResult5Signature(TypedDict):
    chain: List[str]
    status: str


class ToolingXcodeResult6(TypedDict):
    action: Literal["install"]
    file: str
    folder: str
    next: str
    opened_browser: bool
    reason: Literal["no_browser", "downloads_unreadable", "expanded_app", "downloading", "waiting"]
    status: Literal["needs_download"]
    url: str
    version: str


class ToolingXcodeResult7(TypedDict):
    action: Literal["install"]
    command: str
    next: str
    status: Literal["needs_sign_in", "needs_terminal"]
    version: str


class ToolingXcodeResultInUse(TypedDict):
    dir: str
    reason: str
    source: str


class ToolingXcodeResultInUse2(TypedDict):
    error: str


class ToolingXcodeResultInstalledItem(TypedDict):
    dir: str
    simulator_kit: bool
    version: Optional[str]


class ToolingXcodeResultPin(TypedDict):
    dir: str
    exists: bool
    simulator_kit: bool
    version: Optional[str]


class TouchLatencyResult(TypedDict):
    gesture: Literal["tap", "swipe"]
    max_ms: Optional[float]
    median_ms: Optional[float]
    missed: int
    n: int
    p90_ms: Optional[float]
    p99_ms: Optional[float]
    x: float
    y: float


class TraceNode(TypedDict):
    calls: int
    cpu_ms: float
    file: Optional[str]
    name: str
    self_ms: float
    signature: str
    threads: List[str]
    total_ms: float


class _TraceResult(TypedDict):
    bytes: int
    device: str
    format: str
    id: str
    kind: str
    path: str
    platform: Literal["ios", "android"]
    t0: int
    t1: int
    tool: str


class TraceResult(_TraceResult, total=False):
    app: Optional[str]  # None or absent: no value
    artifact: str
    backend_used: str
    dir: str
    fallback_reason: str
    open_with: Optional[str]  # None or absent: no value
    summary: Any
    tool_version: Optional[str]  # None or absent: no value


class _TraceStartResult(TypedDict):
    app: Optional[str]
    backend_used: str
    device: str
    max_s: float
    platform: Literal["ios", "android"]
    started_ms: Optional[int]
    state: str
    trace_id: str


class TraceStartResult(_TraceStartResult, total=False):
    buffer_mb: int
    categories: List[str]
    fallback_reason: str
    template: str


class TracesResult(TypedDict):
    traces: List[TracesResultTracesItem]


class _TracesResultTracesItem(TypedDict):
    app: Optional[str]
    backend_used: str
    device: str
    max_s: float
    platform: Literal["ios", "android"]
    started_ms: Optional[int]
    state: str
    trace_id: str


class TracesResultTracesItem(_TracesResultTracesItem, total=False):
    buffer_mb: int
    categories: List[str]
    template: str


class _TrafficResultItem(TypedDict):
    bytes_in: int
    bytes_out: int
    pid: Optional[int]
    process: str


class TrafficResultItem(_TrafficResultItem, total=False):
    uid: int


class TypeResult(TypedDict, total=False):
    backend_used: str
    clipboard_restored: bool
    fallback_reason: str
    hardware_keyboard: str
    inserted: str
    keyboard_profile: str
    mode: Literal["ime", "ime_keys"]
    not_restored: List[str]
    note: str
    reason: str
    settle_ms: int
    warning: str


class UiUpdatesResult(TypedDict):
    app: str
    duration_ms: int
    exact: bool
    frames: Optional[int]
    framework: str
    limits: List[str]
    nodes: List[UiUpdatesResultNodesItem]
    passes: Optional[int]
    per_frame: Optional[List[UiUpdatesResultPerFrameItem]]
    platform: str
    record: Optional[str]
    skips: Optional[int]
    source: str
    truncated: int
    update_ms: Optional[float]
    updates: int


class _UiUpdatesResultNodesItem(TypedDict):
    causes: List[str]
    file: Optional[str]
    line: Optional[int]
    name: str
    skips: Optional[int]
    total_ms: Optional[float]
    updates: int


class UiUpdatesResultNodesItem(_UiUpdatesResultNodesItem, total=False):
    cause: Optional[Dict[str, int]]  # None or absent: no value


class UiUpdatesResultPerFrameItem(TypedDict):
    t_ms: float
    update_ms: float
    updates: int


class UninstallResult(TypedDict, total=False):
    already: bool
    backend_used: str
    data_kept: bool
    fallback_reason: str
    unparked: bool
    warning: str


class UnlinkResult(TypedDict):
    teardown: List[UnlinkResultTeardownItem]
    unlinked: List[str]


class _UnlinkResultTeardownItem(TypedDict):
    id: str


class UnlinkResultTeardownItem(_UnlinkResultTeardownItem, total=False):
    error: str
    shut_down: bool
    watch: str


class _UnparkResult(TypedDict):
    cont_ms: float
    device: str
    parked: bool
    parked_s: Optional[float]
    ready_ms: Optional[float]


class UnparkResult(_UnparkResult, total=False):
    answer_ms: float
    clock_error: str
    clock_stepped_ms: int
    continued: int
    errors: List[str]
    frozen_ms: Optional[int]  # None or absent: no value
    gone: int
    ready: bool
    ready_error: str
    recovered: int
    skipped: int
    stale_record: bool


class _Usage(TypedDict):
    cpu_pct: Rate
    disk_read_bytes_per_s: Rate
    disk_write_bytes_per_s: Rate
    energy_w: Optional[Rate]
    footprint_bytes: Optional[int]
    id: str
    pids: int
    resident_bytes: Optional[int]


class Usage(_Usage, total=False):
    form_factor: Optional[str]  # None or absent: no value
    guest_ram_resident_bytes: Optional[int]  # None or absent: no value
    kind: Literal["simulator", "emu", "emulator"]
    links: List[str]
    name: str
    pid: int
    platform: str
    sub_platform: Optional[str]  # None or absent: no value


class _UsersResult(TypedDict):
    backend_used: Literal["native", "stock"]
    count: int
    current: Optional[int]
    users: List[UsersResultUsersItem]


class UsersResult(_UsersResult, total=False):
    fallback_reason: str


class UsersResultUsersItem(TypedDict):
    current: bool
    flag_names: List[str]
    flags: int
    id: int
    kind: Literal["full", "guest", "profile", "restricted", "demo", "system"]
    name: str
    running: bool


class Video(TypedDict, total=False):
    bytes: Optional[int]  # None or absent: no value
    codec: Optional[str]  # None or absent: no value
    dropped: int
    fps_max: Optional[int]  # None or absent: no value
    heartbeats: int
    height: Optional[int]  # None or absent: no value
    keyframes: int
    max_size: Optional[int]  # None or absent: no value
    progress: float
    segments: int
    shared_encoder: bool
    state: str
    units: int
    width: Optional[int]  # None or absent: no value


class VisionResult(TypedDict):
    pinching: bool
    pitch: float
    position: List[float]
    yaw: float


class VisualProfile(TypedDict):
    density: float
    height: float
    platform: str
    text_size: Optional[float]
    theme: Optional[str]
    width: float


class _WaitForAppStateResult(TypedDict):
    backend_used: Literal["native", "stock"]
    bundle_id: str
    matched: bool
    pid: Optional[int]
    running: bool
    state: Literal["foreground", "background", "suspended", "terminated"]
    suspended: Optional[bool]
    waited_ms: int


class WaitForAppStateResult(_WaitForAppStateResult, total=False):
    fallback_reason: str


_WaitForResult = TypedDict("_WaitForResult", {
    "for": "Literal[\"appear\", \"disappear\", \"clickable\", \"focused\", \"text_equals\", \"count_stable\", \"stable\"]",
    "matched": "bool",
    "polls": "int",
    "waited_ms": "int",
})


class WaitForResult(_WaitForResult, total=False):
    backend_used: Literal["native", "stock"]
    count: int
    fallback_reason: str
    on_screen: List[str]
    reason: str
    target: Dict[str, Any]


class _WaitIdleResult(TypedDict):
    waited_ms: int


class WaitIdleResult(_WaitIdleResult, total=False):
    backend_used: Literal["native", "stock"]
    bundle_id: str
    criterion: str
    fallback_reason: str
    first_frame_ms: Optional[int]  # None or absent: no value
    frames: int
    height: float
    ignored: List[str]
    path: str
    png: str
    polls: int
    width: float


class _WakeAndUnlockResult(TypedDict):
    backend_used: Literal["native", "stock"]
    state: Dict[str, Any]
    steps: List[Literal["wake", "dismiss", "enter_pin"]]
    unlocked: bool
    was_asleep: bool
    was_locked: bool


class WakeAndUnlockResult(_WakeAndUnlockResult, total=False):
    fallback_reason: str


class _WatchResult(TypedDict):
    cursor: Optional[str]
    frames: List[Dict[str, Any]]


class WatchResult(_WatchResult, total=False):
    ended: bool
    error: str
    reset: bool
    screenshot: WatchResultScreenshot


class _WatchResultScreenshot(TypedDict):
    captured_ns: int
    height: float
    seq: int
    skew_ms: Optional[int]
    width: float


class WatchResultScreenshot(_WatchResultScreenshot, total=False):
    backend_used: str
    fallback_reason: str
    png: str


class _WearResult(TypedDict):
    ambient: WearResultAmbient
    backend_used: Literal["native", "stock"]


class WearResult(_WearResult, total=False):
    fallback_reason: str
    surface: WearResultSurface


class WearResultAmbient(TypedDict):
    reached: Optional[bool]
    requested: Optional[Literal["on", "off"]]
    wakefulness: Optional[str]


class WearResultSurface(TypedDict, total=False):
    active: WearResultSurfaceActive
    applied: Optional[bool]  # None or absent: no value
    command: str
    favorites: List[WearResultSurfaceFavoritesItem]
    index: int
    providers: List[str]
    result: int
    shown: bool


class WearResultSurfaceActive(TypedDict):
    fallback: bool
    favorite_id: Optional[int]
    package: str


class WearResultSurfaceFavoritesItem(TypedDict):
    favorite_id: int
    package: str
    slots: List[WearResultSurfaceFavoritesItemSlotsItem]


class WearResultSurfaceFavoritesItemSlotsItem(TypedDict):
    provider: Optional[str]
    slot: int
    type: float


class _WidgetsResult(TypedDict):
    backend_used: Literal["native", "stock"]


class WidgetsResult(_WidgetsResult, total=False):
    count: int
    fallback_reason: str
    host: WidgetsResultHost
    id: int
    on_home_screen: bool
    provider: str
    providers: List[WidgetsResultProvidersItem]
    removed: bool
    skipped: int
    widgets: List[WidgetsResultWidgetsItem]


class WidgetsResultHost(TypedDict):
    id: int
    package: str


class WidgetsResultProvidersItem(TypedDict):
    categories: List[str]
    min: WidgetsResultProvidersItemMin
    min_resize: WidgetsResultProvidersItemMinResize
    package: str
    provider: str
    resize_mode: float
    update_period_ms: int
    user: int
    zombie: bool


class WidgetsResultProvidersItemMin(TypedDict):
    height: float
    unit: str
    width: float


class WidgetsResultProvidersItemMinResize(TypedDict):
    height: float
    unit: str
    width: float


_WidgetsResultWidgetsItemOptional = TypedDict("_WidgetsResultWidgetsItemOptional", {
    "class": "str",
}, total=False)


class WidgetsResultWidgetsItem(_WidgetsResultWidgetsItemOptional, total=False):
    bounds: Dict[str, Any]
    host: WidgetsResultWidgetsItemHost
    id: int
    name: Optional[str]  # None or absent: no value
    provider: Optional[str]  # None or absent: no value
    simee_bound: bool
    texts: List[str]
    user: int


class WidgetsResultWidgetsItemHost(TypedDict):
    id: int
    package: str


class _WindowModeResult(TypedDict):
    attempts: List[WindowModeResultAttemptsItem]
    backend_used: Literal["native", "stock"]
    bounds: Optional[WindowModeResultBounds]
    changed: bool
    mode: Literal["fullscreen", "freeform", "pip", "split"]
    package: Optional[str]
    previous_mode: Optional[str]
    task: int
    windowing_mode: Optional[str]


class WindowModeResult(_WindowModeResult, total=False):
    fallback_reason: str
    method: str
    restore: List[WindowModeResultRestoreItem]
    settings_before: Dict[str, Optional[str]]


class _WindowModeResultAttemptsItem(TypedDict):
    command: str
    outcome: Literal["ok", "failed", "not_reached"]


class WindowModeResultAttemptsItem(_WindowModeResultAttemptsItem, total=False):
    detail: str


class WindowModeResultBounds(TypedDict):
    bottom: float
    left: float
    right: float
    top: float


class _WindowModeResultRestoreItem(TypedDict):
    action: Literal["put", "delete"]
    key: str
    namespace: Literal["global"]


class WindowModeResultRestoreItem(_WindowModeResultRestoreItem, total=False):
    value: str


class _WsFrame(TypedDict):
    at_ms: int
    dir: Literal["up", "down"]
    fragments: int
    opcode: Literal["text", "binary", "ping", "pong", "close", "invalid"]
    size: int


class WsFrame(_WsFrame, total=False):
    body: Body
    close_code: int
    compressed: bool
    error: str
    payload_dropped: bool


class XcodeFirstRun(TypedDict):
    app: str
    first_launch_done: Optional[bool]
    license_accepted: Optional[bool]
    needs_root: Optional[bool]
    version: Optional[str]

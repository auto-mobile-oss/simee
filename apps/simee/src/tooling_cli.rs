//! `simee tooling ...`: the `tooling_*` methods (docs/api.md, #834). `list` is
//! `tooling_inventory`: one line an item (kind, id, revision, size, use, references), then the AVD
//! homes scanned and the total.

use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Subcommand;
use serde_json::{Value, json};

use crate::license_cli as license;

#[derive(Subcommand)]
pub enum ToolingCmd {
    /// What the host's tools take: Android's system images, simee's renderer, the SDK's own
    /// emulator package (listed, never managed), platform-tools, .downloads, and in every known AVD
    /// home its AVDs, orphan .avd directories and goldens; on macOS also the Xcodes, simulator
    /// runtimes, devices in every known device set, and SDKs paired with a runtime that isn't
    /// installed. Each with its size, what references it and whether a running device uses it.
    /// Changes nothing.
    List(ListArgs),
    /// Which installed Android packages (system images, platform-tools, simee's renderer) have a
    /// newer revision in Google's SDK manifests. Compares each with the newest in the channel it
    /// was installed from, never offers a downgrade, and says how old the manifests are. Reads
    /// the day's manifest cache (fetching a manifest older than that, never an archive) and
    /// changes nothing else. `simee serve` runs one a day and reports only. On macOS also each
    /// Xcode and simulator runtime against what `xcodes` lists, and each SDK's runtime pairing.
    Check(CheckArgs),
    /// The approval policy for tooling updates and cleanup: per class (download, apply, delete)
    /// `ask` (a person says yes), `auto` (no prompt, and only with a lock file naming the exact
    /// revisions: without one it still asks) or `never`. With no flags it prints the policy, what
    /// each class does now, the lock's drift from what is installed, and the pins.
    Policy(PolicyArgs),
    /// Hold an installed package back from updates and cleanup (a system image's id,
    /// `platform-tools`, `simee-renderer`); `--unpin` releases it; with no item, lists the pins.
    Pin(PinArgs),
    /// Which Xcode simee uses, and simee's own pin for it (macOS). With no path it prints the pin,
    /// the Xcode in use and why, and the installed Xcodes. A path (an Xcode app or its
    /// `Contents/Developer`) pins it: simee and every process it starts use that Xcode through
    /// `DEVELOPER_DIR`, with no `sudo` and no change to `xcode-select`. An explicit `DEVELOPER_DIR`
    /// still wins, and so does the release a project's `.xcode-version` names, in that project. `--unpin` releases the pin.
    Xcode(XcodeArgs),
    /// The Android SDK location every front end shares. With no path it prints the saved folder,
    /// the SDK in use and what chose it. A path (an existing directory) saves it: `ANDROID_HOME`
    /// and `ANDROID_SDK_ROOT` still win, and the standard location is the fallback. `--clear`
    /// removes the setting.
    Sdk(SdkArgs),
    /// Install what the SDK lacks, from nothing: a system image (`--api 36`, with `--tag` and
    /// `--abi` defaulting to google_apis and this host's), platform-tools and the renderer. What
    /// is installed is left alone (`stage` and `apply` update it). Goes through the policy's
    /// download class like `stage`, and refuses when the SDK's volume lacks room.
    Install(InstallArgs),
    /// Android system images by short name (`36`, `36/play`, `37.0/google_apis_ps16k`; the ABI is
    /// this host's): `list` shows what the SDK has and what a project file (`simee.toml`) asks
    /// for, `install` fetches images through the same policy, space and license checks as
    /// `install`, and `remove` plans first (what would go, and what an AVD or a golden holds) and
    /// deletes with `--run`.
    Images(ImagesArgs),
    /// Download and unpack the newest revision of installed packages that have an update (see
    /// `check`), beside the SDK: the installed package isn't touched. Goes through the policy's
    /// download class: `ask` prompts (`--yes` answers it), a pin or `never` refuses, and it refuses
    /// with the numbers when the SDK's volume lacks room. A complete stage is reused and a
    /// partial download resumes.
    Stage(StageArgs),
    /// Switch staged packages in. The installed copy is kept as the package's one rollback copy
    /// (until the next good apply, or 7 days). Never a downgrade. Refused while a running device
    /// uses the package, unless `--when idle`, which waits for it. Goes through the policy's apply
    /// class. Naming `simee-renderer` fetches and switches the renderer in one step.
    Apply(ApplyArgs),
    /// Restore a package's rollback copy: the revision before the last apply comes back, and the
    /// installed one becomes the rollback copy. Same policy and in-use checks as `apply`.
    Rollback(RollbackArgs),
    /// Clean up the Android SDK in two steps. With no `--plan-token` it plans and deletes nothing:
    /// the candidates (unused system images, old renderer revisions, rollback copies past 7 days,
    /// stale partial downloads and stages, goldens of a missing image; `--compact` adds holes
    /// punched in idle images), what is kept and why, and a plan token. `clean --plan-token T`
    /// runs that reviewed plan and no other, checking each item again right before it is touched,
    /// and asks first (`--yes` answers). Devices (AVDs) go only by name
    /// (`--device`), or all at once with `--all-devices --yes-all-devices`. `--platform ios` plans
    /// simulator disk instead: the caches of devices that aren't running and runtimes nothing needs.
    Clean(CleanArgs),
    /// Set up Xcode on macOS: plans from what is here (each Xcode's license and first launch, the
    /// runtimes its SDKs are paired with), prints every command it would run and every license it
    /// would accept, and asks once. Your yes runs the whole plan without further prompts. An Xcode that
    /// isn't installed comes through your browser: simee opens Apple's page, you sign in there, and simee
    /// installs the .xip it finds in Downloads. Then `sudo xcodebuild -license accept` and `-runFirstLaunch`,
    /// and `xcodebuild -downloadPlatform`.
    /// A sudo password, or a download that takes longer, stops the run and says what is
    /// left; do that, then `setup` again finishes the plan. `--platform android` sets up Android
    /// on any host: the SDK packages it lacks, and on Windows the Hypervisor Platform behind one UAC
    /// prompt you approve; the run stops for a restart (simee never restarts), and `setup` again
    /// with the same token finishes it.
    Setup(SetupArgs),
}

/// What `--os` takes: the simulator OSes an Apple call can be limited to (#6185).
const OSES: [&str; 4] = ["ios", "tvos", "watchos", "visionos"];

/// Puts `--os` in `params` when it was given; without it the host's `SIMEE_APPLE_OSES` applies.
fn limit(params: &mut Value, os: Vec<String>) {
    if !os.is_empty() {
        params["os"] = json!(os);
    }
}

/// The simulator OSes an answer was limited to, and what limited it; nothing for a whole one.
fn print_scope(r: &Value, out: &mut dyn Write) -> Result<()> {
    let oses: Vec<&str> = r["scoped_to"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if !oses.is_empty() {
        let by = if r["scoped_by"] == "os" { "--os" } else { r["scoped_by"].as_str().unwrap_or("?") };
        writeln!(out, "only {} ({by})", oses.join(", "))?;
    }
    Ok(())
}

/// `simee tooling setup`'s arguments.
#[derive(clap::Args)]
pub struct SetupArgs {
    /// The Xcode release to set up (`26.4`); default: the one simee uses, or the newest installed.
    #[arg(long)]
    pub xcode: Option<String>,
    /// A simulator runtime to have paired with it: iOS (default), watchOS, tvOS, visionOS; repeat for more.
    #[arg(long = "runtime")]
    pub runtimes: Vec<String>,
    /// Apple: only these simulator OSes, `ios`, `tvos`, `watchos`, `visionos` (repeat it, or separate them with commas);
    /// default `SIMEE_APPLE_OSES`, else all. A `--runtime` outside them is refused.
    #[arg(long, value_delimiter = ',', value_parser = OSES)]
    pub os: Vec<String>,
    /// Also point xcode-select at that Xcode (sudo).
    #[arg(long)]
    pub select: bool,
    /// Try `sudo -n` for the steps that need root although this user isn't in the `admin` group: for
    /// one an administrator gave a sudo rule. Without it simee prints a script for an administrator.
    #[arg(long)]
    pub try_sudo: bool,
    /// How an Xcode that isn't installed gets here. `auto` and `native`: your browser; `stock`: `xcodes`, when it is installed.
    #[arg(long, value_parser = ["auto", "native", "stock"])]
    pub backend: Option<String>,
    /// Refuse a downloaded .xip with another SHA-256.
    #[arg(long, value_name = "HEX")]
    pub xip_sha256: Option<String>,
    /// `android`: set up Android instead (the SDK packages; on Windows the Hypervisor Platform,
    /// with one UAC prompt and a restart). Default `ios`.
    #[arg(long)]
    pub platform: Option<String>,
    /// Android: the system image's API level (default 36).
    #[arg(long, requires = "platform")]
    pub api: Option<String>,
    /// Android: the system image's tag (default google_apis).
    #[arg(long, requires = "platform")]
    pub tag: Option<String>,
    /// Android: accept the license of what is downloaded (the Android Software Development Kit
    /// License for most packages); without it a download stops with `needs_license`.
    /// `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1` does the same.
    #[arg(long, requires = "platform")]
    pub accept_android_sdk_license: bool,
    /// Only print the plan and its token (with `--json`, the plan as JSON).
    #[arg(long, conflicts_with = "plan_token")]
    pub plan: bool,
    /// Run the plan this token came from without asking (a plan you reviewed, with the same flags).
    #[arg(long)]
    pub plan_token: Option<String>,
    /// JSON output; only with `--plan` or `--plan-token`, so a yes is never asked for a plan not shown.
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling clean`'s arguments.
#[derive(clap::Args)]
pub struct CleanArgs {
    /// `ios`: simulator device caches (`Library/Caches` and `tmp` in each app) and runtimes nothing
    /// needs, instead of the Android SDK. Not with `--compact` or the device flags.
    #[arg(long)]
    pub platform: Option<String>,
    /// Also plan holes punched in the zero runs of idle images (reads every image once).
    #[arg(long)]
    pub compact: bool,
    /// Offer partial downloads and unapplied stages this old (default 14); with a value, unused
    /// images and devices too only when they are this old.
    #[arg(long)]
    pub older_than_days: Option<u64>,
    /// List AVDs and orphan directories with files in them as candidates (deleted only by name).
    #[arg(long)]
    pub include_devices: bool,
    /// Run the plan this token came from (the same flags as the plan).
    #[arg(long)]
    pub plan_token: Option<String>,
    /// Run only these candidates of the plan (ids or paths); default: all but devices.
    #[arg(long = "only")]
    pub only: Vec<String>,
    /// Delete this device (an AVD); repeat for more. Implies `--include-devices`.
    #[arg(long = "device")]
    pub devices: Vec<String>,
    /// Delete every device the plan lists. Implies `--include-devices`; asks once more.
    #[arg(long)]
    pub all_devices: bool,
    /// Answer the policy's prompt: a person already agreed.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Answer the bulk device prompt too (with `--all-devices`).
    #[arg(long)]
    pub yes_all_devices: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling install`'s arguments.
#[derive(clap::Args)]
pub struct InstallArgs {
    /// What to install: `system-image` (needs `--api`), `platform-tools`, `simee-renderer`;
    /// default: all three with `--api`, the last two without.
    pub items: Vec<String>,
    /// The system image's API level, such as 36.
    #[arg(long)]
    pub api: Option<String>,
    /// The system image's tag (default google_apis).
    #[arg(long)]
    pub tag: Option<String>,
    /// The system image's ABI (default: this host's).
    #[arg(long)]
    pub abi: Option<String>,
    /// The channel to take the image from: stable (default), beta, dev or canary.
    #[arg(long)]
    pub channel: Option<String>,
    /// Say what would be downloaded and change nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Answer the policy's prompt: a person already agreed. It does not accept a license.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Accept the license of what is downloaded (the Android Software Development Kit License for
    /// most packages). A run with no terminal, or with --yes, downloads nothing without it.
    /// `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1` does the same.
    #[arg(long)]
    pub accept_android_sdk_license: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling images`'s arguments.
#[derive(clap::Args)]
pub struct ImagesArgs {
    /// `list` (default), `install` or `remove`.
    #[arg(value_parser = ["list", "install", "remove"], default_value = "list")]
    pub action: String,
    /// Short image names: `36`, `36/play`, `34/google_apis_playstore`. `install` with none takes
    /// the project file's.
    pub images: Vec<String>,
    /// The channel to take an image from: stable (default), beta, dev or canary.
    #[arg(long)]
    pub channel: Option<String>,
    /// `install`: say what would be downloaded and change nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// `remove`: delete what the plan says would go, after asking.
    #[arg(long)]
    pub run: bool,
    /// Answer the policy's prompt: a person already agreed. It does not accept a license.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Accept the license of what is downloaded. `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1` does the same.
    #[arg(long)]
    pub accept_android_sdk_license: bool,
    #[arg(long)]
    pub json: bool,
}

/// `--cache`: a directory made absolute here, an address (`https://`, `s3://`) as given.
fn absolute_cache(cache: &str) -> anyhow::Result<String> {
    if cache.contains("://") {
        return Ok(cache.to_owned());
    }
    std::path::absolute(cache).map(|p| p.display().to_string()).with_context(|| format!("cache path '{cache}'"))
}

/// `simee tooling stage`'s arguments.
#[derive(clap::Args)]
pub struct StageArgs {
    /// Packages to stage (as `list` shows them); default: every one with an update.
    pub items: Vec<String>,
    /// The channel to follow for a package simee didn't install: stable (default), beta, dev or canary.
    #[arg(long)]
    pub channel: Option<String>,
    /// `android` (default): SDK packages. `ios`: simulator runtimes, named by build (`ios:24B8118`).
    #[arg(long, value_parser = ["android", "ios"], default_value = "android")]
    pub platform: String,
    /// Apple: only these simulator OSes, `ios`, `tvos`, `watchos`, `visionos` (repeat it, or separate them with commas);
    /// default `SIMEE_APPLE_OSES`, else all. An item outside them is refused.
    #[arg(long, value_delimiter = ',', value_parser = OSES)]
    pub os: Vec<String>,
    /// Answer the policy's prompt: a person already agreed. It does not accept a license.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Android: accept the license of what is downloaded (see `tooling install`).
    #[arg(long)]
    pub accept_android_sdk_license: bool,
    /// iOS: where a runtime comes from. `auto` (default): the cache, then Apple's public catalog (once the
    /// Xcode license is accepted), then `xcodebuild`. `installed` downloads and stages nothing: it stores the image of a
    /// runtime this Mac has installed in the cache.
    #[arg(long, value_parser = ["auto", "catalog", "xcodebuild", "cache", "installed"])]
    pub source: Option<String>,
    /// iOS: a shared download cache, a directory (read and filled), a read-only https mirror, or
    /// `s3://bucket/prefix` (docs/farm.md "A shared runtime cache"); default `SIMEE_RUNTIME_CACHE`.
    #[arg(long)]
    pub cache: Option<String>,
    /// iOS: store what this stage fetched in the `s3://` cache too, for the other hosts. It needs credentials that may write there.
    #[arg(long)]
    pub cache_write: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling apply`'s arguments.
#[derive(clap::Args)]
pub struct ApplyArgs {
    /// Packages to apply; default: every staged one.
    pub items: Vec<String>,
    /// `now` (default): refuse a package a running device uses. `idle`: wait for those devices to stop.
    #[arg(long, value_parser = ["now", "idle"])]
    pub when: Option<String>,
    /// How long `--when idle` waits, in seconds (default 3600, at most a day).
    #[arg(long)]
    pub wait_secs: Option<u64>,
    /// `android` (default): SDK packages. `ios`: staged simulator runtimes (`ios:24B8118`).
    #[arg(long, value_parser = ["android", "ios"], default_value = "android")]
    pub platform: String,
    /// iOS: skip building the new runtime's dyld shared cache after the add.
    #[arg(long)]
    pub no_prewarm: bool,
    /// Answer the policy's prompt: a person already agreed.
    #[arg(long, short = 'y')]
    pub yes: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling rollback`'s arguments.
#[derive(clap::Args)]
pub struct RollbackArgs {
    /// The package to roll back (as `list` shows it).
    pub item: String,
    #[arg(long, value_parser = ["now", "idle"])]
    pub when: Option<String>,
    #[arg(long)]
    pub wait_secs: Option<u64>,
    #[arg(long, short = 'y')]
    pub yes: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling check`'s arguments.
#[derive(clap::Args)]
pub struct CheckArgs {
    /// The channel to follow for a package simee didn't install: stable (default), beta, dev or canary.
    #[arg(long)]
    pub channel: Option<String>,
    /// Fetch every manifest again instead of using the day's cache.
    #[arg(long, conflicts_with = "offline")]
    pub refresh: bool,
    /// Read the cached manifests only: no network.
    #[arg(long)]
    pub offline: bool,
    /// Only android or ios (default: both; ios only on macOS).
    #[arg(long)]
    pub platform: Option<String>,
    /// Apple: only these simulator OSes, `ios`, `tvos`, `watchos`, `visionos` (repeat it, or separate them with commas);
    /// default `SIMEE_APPLE_OSES`, else all.
    #[arg(long, value_delimiter = ',', value_parser = OSES)]
    pub os: Vec<String>,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling policy`'s arguments.
#[derive(clap::Args)]
pub struct PolicyArgs {
    /// ask, auto or never.
    #[arg(long)]
    pub download: Option<String>,
    #[arg(long)]
    pub apply: Option<String>,
    #[arg(long)]
    pub delete: Option<String>,
    /// The maintenance window for an automatic apply, HH:MM-HH:MM local time; `none` clears it.
    #[arg(long)]
    pub window: Option<String>,
    /// Use this lock file instead of the default one in the state directory.
    #[arg(long)]
    pub lock: Option<String>,
    /// Write the lock file from what is installed now (never over an existing one).
    #[arg(long)]
    pub snapshot_lock: bool,
    /// Don't ask before setting a class to `auto`.
    #[arg(long, short = 'y')]
    pub yes: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling pin`'s arguments.
#[derive(clap::Args)]
pub struct PinArgs {
    pub item: Option<String>,
    #[arg(long)]
    pub unpin: bool,
    /// Don't ask before unpinning.
    #[arg(long, short = 'y')]
    pub yes: bool,
    #[arg(long)]
    pub json: bool,
}

/// `simee tooling xcode`'s arguments.
#[derive(clap::Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub struct XcodeArgs {
    #[command(subcommand)]
    pub action: Option<XcodeAction>,
    /// The Xcode app (`/Applications/Xcode-26.6.app`) or its `Contents/Developer` to pin.
    pub path: Option<String>,
    /// Release the pin.
    #[arg(long, conflicts_with = "path")]
    pub unpin: bool,
    #[arg(long)]
    pub json: bool,
}

/// What `simee tooling xcode` does besides read and pin (#3662).
#[derive(clap::Subcommand)]
pub enum XcodeAction {
    /// The installed Xcodes (and which can be removed) and the releases Apple has published, read
    /// from xcodereleases.com and cached for a day.
    List {
        /// Fetch the list again, whatever the cache holds.
        #[arg(long)]
        refresh: bool,
        /// Include betas, release candidates and developer previews.
        #[arg(long)]
        prerelease: bool,
        /// How many releases to show.
        #[arg(long, default_value_t = 20)]
        limit: u64,
        #[arg(long)]
        json: bool,
    },
    /// Install a release: opens Apple's download page in your browser, where you sign in, and waits for its .xip
    /// in Downloads; or takes one you have (`--xip`), or downloads one from your server or bucket (`--from`). It
    /// checks the digest (when given, or when the project's .simee/tooling.toml has it as `xcode_xip_sha256`),
    /// Apple's signature and the archive's checksums, expands it and checks the app. It replaces nothing,
    /// uses no sudo and accepts no license; it says what is left for `simee tooling xcode prepare`.
    Install {
        /// The final release (`27.2`).
        version: String,
        /// The .xip, or a folder that holds one named for the release (default: your browser gets it).
        #[arg(long, value_name = "FILE|FOLDER")]
        xip: Option<PathBuf>,
        /// Download the .xip from here: its https address, `s3://bucket/key.xip`, or `s3://bucket/prefix/` for the one
        /// there named for the release. A bucket takes this Mac's AWS credentials, as the shared runtime cache does.
        #[arg(long, value_name = "ADDRESS", conflicts_with = "xip")]
        from: Option<String>,
        /// How long to wait for your browser's download (default 30, at most 360); the same command again goes on.
        #[arg(long, value_name = "MINUTES", conflicts_with_all = ["xip", "from"], value_parser = clap::value_parser!(u64).range(..=360))]
        wait_minutes: Option<u64>,
        /// Refuse a .xip with another SHA-256.
        #[arg(long, value_name = "HEX")]
        xip_sha256: Option<String>,
        /// The folder the app goes in (default: SIMEE_XCODE_DIR, else /Applications).
        #[arg(long, value_name = "FOLDER")]
        dir: Option<PathBuf>,
        /// `native`: simee's own reader; `stock`: `xip --expand`; `auto`: native, and stock for a format it doesn't read.
        /// Without `--xip` and `--from`, `stock` is xcodes, else mas (the newest release only), when one is installed.
        #[arg(long, value_parser = ["auto", "native", "stock"])]
        backend: Option<String>,
        /// Also save it as simee's pin. A project's own file still decides in that project.
        #[arg(long)]
        pin: bool,
        #[arg(long)]
        json: bool,
    },
    /// What of an Xcode's setup needs root (its license, first launch, `--select`'s xcode-select), for a
    /// host whose user can't use sudo: `--print` prints the script an administrator runs once. It
    /// accepts the license only when run with `--accept-license`; simee runs none of it. The Xcode has to be
    /// in /Applications.
    Prepare {
        /// Print only the script, to save or pipe.
        #[arg(long, conflicts_with = "json")]
        print: bool,
        /// The installed release (`26.4`); without it, the Xcode simee uses.
        #[arg(long, value_name = "VERSION")]
        xcode: Option<String>,
        /// Also point xcode-select at it.
        #[arg(long)]
        select: bool,
        #[arg(long)]
        json: bool,
    },
    /// Move an installed Xcode to the Trash. Refuses the one in use, simee's pin, a project's
    /// `.xcode-version` or `.simee/tooling.toml` pin, and one a booted device runs from.
    Remove {
        /// The release (`16.2`) or the Xcode app (`/Applications/Xcode-16.2.app`).
        target: String,
        /// Say what would happen and move nothing.
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
}

/// `simee tooling sdk`'s arguments.
#[derive(clap::Args)]
pub struct SdkArgs {
    /// The SDK folder to save (absolute, an existing directory).
    pub path: Option<String>,
    /// Remove the saved folder.
    #[arg(long, conflicts_with = "path")]
    pub clear: bool,
    #[arg(long)]
    pub json: bool,
}

/// Asks a person a yes/no question; `None` when nobody can be asked (stdin isn't a terminal).
pub type Ask<'a> = &'a mut dyn FnMut(&str) -> Result<Option<bool>>;

/// `simee tooling list`'s arguments.
#[derive(clap::Args)]
pub struct ListArgs {
    /// Only this kind: system_image, renderer, ffmpeg, sdk_emulator, platform_tools, downloads, avd,
    /// orphan_avd_dir, golden, xcode, sim_runtime, sim_device.
    #[arg(long)]
    pub kind: Option<String>,
    /// Only android or ios (default: both; ios only on macOS).
    #[arg(long)]
    pub platform: Option<String>,
    /// Apple: only these simulator OSes, `ios`, `tvos`, `watchos`, `visionos` (repeat it, or separate them with commas);
    /// default `SIMEE_APPLE_OSES`, else all. What is installed stays listed.
    #[arg(long, value_delimiter = ',', value_parser = OSES)]
    pub os: Vec<String>,
    /// Skip the size walk (faster on a large SDK).
    #[arg(long)]
    pub no_sizes: bool,
    /// List the AVD homes recorded earlier that are gone (by default they fold into one count).
    #[arg(long)]
    pub missing: bool,
    #[arg(long)]
    pub json: bool,
}

/// Whether the call may get an Xcode: it runs in this process, whose screen its browser opens on and whose Ctrl-C
/// must end it cleanly.
pub fn gets_xcode(method: &str, params: &Value) -> bool {
    match method {
        "tooling_xcode" => params["action"] == "install",
        "tooling_setup" => params["platform"] != "android",
        _ => false,
    }
}

/// Whether the call may store a runtime in a shared cache, where a Ctrl-C must not leave half a copy or upload.
pub fn fills_a_cache(method: &str, params: &Value) -> bool {
    sim_api::stores_runtime(method, params)
}

pub fn run(command: ToolingCmd, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, ask: Ask) -> Result<()> {
    match command {
        ToolingCmd::Policy(a) => policy(a, call, out, ask)?,
        ToolingCmd::Check(CheckArgs { channel, refresh, offline, platform, os, json }) => {
            let mut params = json!({"channel": channel, "refresh": refresh, "offline": offline});
            if let Some(p) = platform {
                params["platform"] = json!(p);
            }
            limit(&mut params, os);
            let r = call("tooling_check", params)?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else if r["platform"] == "ios" {
                print_apple_check(&r, out)?;
            } else {
                print_check(&r, out)?;
                if r["apple"].is_object() {
                    print_apple_check(&r["apple"], out)?;
                }
            }
        }
        ToolingCmd::Pin(PinArgs { item, unpin, yes, json }) => {
            if unpin && !yes {
                let what = item.as_deref().unwrap_or("it");
                agree(ask, &format!("Unpin {what}? Updates and cleanup can then reach it."), "unpinning")?;
            }
            let r = call("tooling_pin", json!({"item": item, "unpin": unpin}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else {
                match (item, r["changed"].as_bool()) {
                    (Some(i), Some(true)) => writeln!(out, "{} {i}", if unpin { "unpinned" } else { "pinned" })?,
                    (Some(i), _) => writeln!(out, "{i} was already {}", if unpin { "not pinned" } else { "pinned" })?,
                    (None, _) => {}
                }
                print_pins(&r["pins"], out)?;
            }
        }
        ToolingCmd::Xcode(XcodeArgs { action: Some(action), .. }) => {
            let (r, json) = match action {
                XcodeAction::List { refresh, prerelease, limit, json } => {
                    (call("tooling_xcode", json!({"action": "list", "refresh": refresh, "prerelease": prerelease, "limit": limit}))?, json)
                }
                XcodeAction::Install { version, xip, from, wait_minutes, xip_sha256, dir, backend, pin, json } => {
                    // Absolute here: a server that takes the call has another working directory.
                    let absolute = |p: PathBuf| std::path::absolute(&p).with_context(|| p.display().to_string());
                    let params = json!({
                        "action": "install", "version": version, "xip": xip.map(absolute).transpose()?, "from": from,
                        "timeout_ms": wait_minutes.map(|m| m * 60_000), "xip_sha256": xip_sha256,
                        "dir": dir.map(absolute).transpose()?, "backend": backend, "pin": pin,
                    });
                    (call("tooling_xcode", params)?, json)
                }
                XcodeAction::Prepare { print, xcode, select, json } => {
                    let r = call("tooling_xcode", json!({"prepare": "plan", "version": xcode, "select": select}))?;
                    if print {
                        let Some(script) = r["script"].as_str() else { anyhow::bail!("no script: {}", text(&r["next"])) };
                        write!(out, "{script}")?;
                        return Ok(());
                    }
                    (r, json)
                }
                XcodeAction::Remove { target, dry_run, json } => {
                    let key = if target.starts_with('/') { "developer_dir" } else { "version" };
                    (call("tooling_xcode", json!({"action": "remove", key: target, "dry_run": dry_run}))?, json)
                }
            };
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else {
                print_xcode_action(&r, out)?;
            }
            // `install 27.2 && build` must not go on without the Xcode.
            if let Some(what) = r["status"].as_str().filter(|s| r["action"] == "install" && s.starts_with("needs_")) {
                let message = format!("Xcode {} isn't installed yet: {what}", text(&r["version"]));
                return Err(crate::perf_cli::CheckExit { code: 1, message }.into());
            }
        }
        ToolingCmd::Xcode(XcodeArgs { path, unpin, json, action: None }) => {
            let r = call("tooling_xcode", json!({"developer_dir": path, "unpin": unpin}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else {
                print_xcode(&r, path.is_some() || unpin, out)?;
            }
        }
        ToolingCmd::Sdk(SdkArgs { path, clear, json }) => {
            let r = call("tooling_sdk", json!({"path": path, "clear": clear}))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else {
                print_sdk(&r, path.is_some() || clear, out)?;
            }
        }
        ToolingCmd::Install(InstallArgs { items, api, tag, abi, channel, dry_run, yes, accept_android_sdk_license, json }) => {
            let mut params = json!({"items": (!items.is_empty()).then_some(items), "api": api, "tag": tag, "abi": abi, "channel": channel, "dry_run": dry_run});
            license::param(&mut params, accept_android_sdk_license);
            change("tooling_install", params, yes, json, call, out, ask)?;
        }
        ToolingCmd::Images(a) => images(a, call, out, ask)?,
        ToolingCmd::Stage(StageArgs {
            items,
            channel,
            platform,
            os,
            yes,
            accept_android_sdk_license,
            source,
            cache,
            cache_write,
            json,
        }) => {
            let mut params = json!({"items": (!items.is_empty()).then_some(items), "channel": channel});
            if platform == "ios" {
                params["platform"] = json!("ios");
                params["source"] = json!(source);
                // A path is the caller's: the server it is forwarded to runs elsewhere.
                params["cache"] = json!(cache.map(|c| absolute_cache(&c)).transpose()?);
                limit(&mut params, os);
                if cache_write {
                    params["cache_write"] = json!(true);
                }
            } else if source.is_some() || cache.is_some() || cache_write || !os.is_empty() {
                return Err(anyhow::anyhow!("--source, --cache, --cache-write and --os are for iOS runtimes: add --platform ios"));
            } else {
                license::param(&mut params, accept_android_sdk_license);
            }
            change("tooling_stage", params, yes, json, call, out, ask)?;
        }
        ToolingCmd::Apply(ApplyArgs { items, when, wait_secs, platform, no_prewarm, yes, json }) => {
            let mut params = json!({"items": (!items.is_empty()).then_some(items), "when": when, "wait_secs": wait_secs});
            if platform == "ios" {
                params["platform"] = json!("ios");
                if no_prewarm {
                    params["prewarm"] = json!(false);
                }
            } else if no_prewarm {
                return Err(anyhow::anyhow!("--no-prewarm is for iOS runtimes: add --platform ios"));
            }
            change("tooling_apply", params, yes, json, call, out, ask)?;
        }
        ToolingCmd::Rollback(RollbackArgs { item, when, wait_secs, yes, json }) => {
            change("tooling_rollback", json!({"item": item, "when": when, "wait_secs": wait_secs}), yes, json, call, out, ask)?;
        }
        ToolingCmd::Clean(a) => clean(a, call, out, ask)?,
        ToolingCmd::Setup(a) => setup(a, call, out, ask)?,
        ToolingCmd::List(ListArgs { kind, platform, os, no_sizes, json, missing }) => {
            let mut params = json!({"kind": kind, "sizes": !no_sizes});
            if let Some(p) = platform {
                params["platform"] = json!(p);
            }
            limit(&mut params, os);
            let r = call("tooling_inventory", params)?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
                return Ok(());
            }
            if r["platform"] == "ios" {
                print_apple_inventory(&r, out)?;
            } else {
                print_inventory(&r, missing, out)?;
                if r["apple"].is_object() {
                    print_apple_inventory(&r["apple"], out)?;
                }
            }
            if let Some(hint) = sim_api::update_hint() {
                eprintln!("{hint}");
            }
        }
    }
    Ok(())
}

/// `tooling clean`: the plan, or with `--plan-token` that plan's run.
fn clean(a: CleanArgs, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, ask: Ask) -> Result<()> {
    let CleanArgs {
        platform,
        compact,
        older_than_days,
        include_devices,
        plan_token,
        only,
        devices,
        all_devices,
        yes,
        yes_all_devices,
        json,
    } = a;
    let include_devices = include_devices || !devices.is_empty() || all_devices;
    let mut params = json!({"compact": compact, "older_than_days": older_than_days, "include_devices": include_devices});
    if let Some(p) = platform {
        params["platform"] = json!(p);
    }
    let Some(token) = plan_token else {
        let r = call("tooling_cleanup", params)?;
        if json {
            writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        } else {
            print_plan(&r, out)?;
        }
        return Ok(());
    };
    params["dry_run"] = json!(false);
    params["plan_token"] = json!(token);
    params["only"] = json!((!only.is_empty()).then_some(only));
    params["devices"] = json!((!devices.is_empty()).then_some(devices));
    params["all_devices"] = json!(all_devices);
    params["confirm"] = json!(yes);
    let mut bulk = yes_all_devices;
    if all_devices && !bulk {
        agree(ask, "Delete EVERY device the plan lists, with everything on it?", "deleting all devices")?;
        bulk = true;
    }
    params["confirm_all_devices"] = json!(bulk);
    let mut r = call("tooling_cleanup", params.clone())?;
    let pending: Vec<&Value> = r["results"].as_array().into_iter().flatten().filter(|i| i["status"] == "needs_confirmation").collect();
    if !yes && !pending.is_empty() {
        let lines: Vec<String> =
            pending.iter().map(|i| format!("{} {}: {}", text(&i["kind"]), text(&i["id"]), text(&i["would"]))).collect();
        agree(ask, &format!("{}\nGo ahead?", lines.join("\n")), "this cleanup")?;
        params["confirm"] = json!(true);
        r = call("tooling_cleanup", params)?;
    }
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else if r["status"] == "replanned" {
        writeln!(out, "{}", text(&r["note"]))?;
        print_plan(&r, out)?;
    } else {
        print_clean_results(&r, out)?;
    }
    Ok(())
}

/// `tooling setup`: the plan, one yes for all of it, then the run.
fn setup(a: SetupArgs, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, ask: Ask) -> Result<()> {
    let SetupArgs {
        xcode,
        runtimes,
        os,
        select,
        try_sudo,
        backend,
        xip_sha256,
        platform,
        api,
        tag,
        accept_android_sdk_license,
        plan,
        plan_token,
        json,
    } = a;
    let android = platform.as_deref() == Some("android");
    let mut params = if android {
        if xcode.is_some() || !runtimes.is_empty() || select || try_sudo || backend.is_some() || xip_sha256.is_some() || !os.is_empty() {
            anyhow::bail!(
                "`--xcode`, `--runtime`, `--os`, `--select`, `--backend`, `--xip-sha256` and `--try-sudo` are Apple's: Android's setup takes `--api` and `--tag`"
            );
        }
        json!({"platform": "android", "api": api, "tag": tag})
    } else {
        let mut p = json!({"xcode": xcode, "select": select});
        if let Some(platform) = platform {
            p["platform"] = json!(platform);
        }
        p
    };
    if !runtimes.is_empty() {
        params["runtimes"] = json!(runtimes);
    }
    limit(&mut params, os);
    if try_sudo {
        params["try_sudo"] = json!(true);
    }
    for (key, given) in [("backend", backend), ("xip_sha256", xip_sha256)] {
        if let Some(v) = given {
            params[key] = json!(v);
        }
    }
    // The yes is asked only after the plan is on screen: JSON output either prints the plan
    // (`--plan`) or runs one already reviewed (`--plan-token`), never asks with the plan unseen.
    if json && !plan && plan_token.is_none() {
        anyhow::bail!(
            "`--json` needs `--plan` (print the plan and its token) or `--plan-token` (run a plan you reviewed): without either, the \
             consent would be asked for commands you haven't seen"
        );
    }
    let token = match plan_token {
        Some(t) => t,
        None => {
            let r = call("tooling_setup_plan", params.clone())?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
                return Ok(());
            }
            print_setup_plan(&r, out)?;
            let steps = r["steps"].as_array().map_or(0, Vec::len);
            if plan || steps == 0 || r["blocked"].is_string() {
                return Ok(());
            }
            let licenses: Vec<String> = r["licenses"].as_array().into_iter().flatten().map(|l| text(&l["name"])).collect();
            let accept = if licenses.is_empty() { String::new() } else { format!(" and accept the {}", licenses.join(", ")) };
            let what = if steps == 1 { "this command".to_owned() } else { format!("these {steps} commands") };
            let prompts = match r["prompts"].as_u64() {
                Some(1) => " (one UAC prompt you approve)".to_owned(),
                Some(n) if n > 1 => format!(" ({n} UAC prompts you approve)"),
                _ => String::new(),
            };
            agree(ask, &format!("Run {what}{prompts}{accept}?"), "this setup")?;
            text(&r["plan_token"])
        }
    };
    params["plan_token"] = json!(token);
    // Only the run downloads: `tooling_setup_plan` takes no acceptance.
    if android {
        license::param(&mut params, accept_android_sdk_license);
    }
    let r = call("tooling_setup", params)?;
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        return Ok(());
    }
    if r["status"] == "replanned" {
        writeln!(out, "{}", text(&r["note"]))?;
        return print_setup_plan(&r, out);
    }
    for i in r["results"].as_array().into_iter().flatten() {
        writeln!(out, "{:<14} {}", text(&i["status"]), text(if i["command"].is_string() { &i["command"] } else { &i["what"] }))?;
        if let Some(why) = i["reason"].as_str() {
            writeln!(out, "               {why}")?;
        }
        if let Some(note) = i["note"].as_str() {
            writeln!(out, "               {note}")?;
        }
    }
    for l in r["licenses_accepted"].as_array().into_iter().flatten() {
        writeln!(
            out,
            "accepted {} ({}) for {}",
            text(&l["name"]),
            l["license_id"].as_str().unwrap_or("version unknown"),
            text(&l["xcode"])
        )?;
    }
    if let Some(why) = r["stopped"].as_str() {
        writeln!(out, "stopped ({}): {why}", r["status"].as_str().unwrap_or("stopped"))?;
    }
    writeln!(out, "log: {}", text(&r["log"]))?;
    Ok(())
}

fn print_setup_plan(r: &Value, out: &mut dyn Write) -> Result<()> {
    print_scope(r, out)?;
    for h in r["detected"]["helpers"].as_array().into_iter().flatten() {
        let found = match (h["path"].as_str(), h["version"].as_str()) {
            (Some(p), Some(v)) => format!("{v} at {p}"),
            (Some(p), None) => p.to_owned(),
            _ => "not installed".to_owned(),
        };
        writeln!(out, "{:<7} {found}  ({})", text(&h["name"]), text(&h["for"]))?;
    }
    if let Some(h) = r["whpx"].as_object() {
        writeln!(out, "hypervisor  {}: {}", h["state"].as_str().unwrap_or("?"), h["reason"].as_str().unwrap_or(""))?;
    }
    if let Some(t) = r["target"].as_object() {
        writeln!(out, "Xcode   {}  ({})", t["app"].as_str().unwrap_or("?"), t["why"].as_str().unwrap_or(""))?;
    }
    if let Some(b) = r["blocked"].as_str() {
        writeln!(out, "blocked: {b}")?;
        return Ok(());
    }
    for (n, s) in r["steps"].as_array().into_iter().flatten().enumerate() {
        writeln!(out, "{}. {}", n + 1, text(&s["what"]))?;
        match s["command"].as_str() {
            Some(c) => writeln!(out, "   $ {c}")?,
            None => writeln!(out, "   (an administrator runs this)")?,
        }
    }
    for l in r["licenses"].as_array().into_iter().flatten() {
        let version = l["license_id"].as_str().map_or(String::new(), |v| format!(" ({v})"));
        writeln!(out, "accepts {}{version}: {}", text(&l["name"]), text(&l["covers"]))?;
    }
    for n in r["notes"].as_array().into_iter().flatten() {
        writeln!(out, "note: {}", text(n))?;
    }
    if r["steps"].as_array().is_some_and(|s| !s.is_empty()) {
        writeln!(out, "plan token: {}", text(&r["plan_token"]))?;
    } else {
        writeln!(out, "{}", text(&r["next"]))?;
    }
    Ok(())
}

fn print_plan(r: &Value, out: &mut dyn Write) -> Result<()> {
    if let Some(note) = r["note"].as_str().filter(|_| r["status"] != "replanned") {
        writeln!(out, "{note}")?;
    }
    for c in r["candidates"].as_array().into_iter().flatten() {
        let bytes = c["bytes"].as_u64().map_or(String::new(), |b| format!("  {}", size(b)));
        let device = if c["device"] == true { "  [device: by name only]" } else { "" };
        let verb = match c["step"].as_str() {
            Some("compact") => "compact",
            Some("clear") => "clear  ",
            _ => "delete ",
        };
        writeln!(out, "{verb} {}  {}{bytes}{device}  {}", text(&c["kind"]), text(&c["id"]), text(&c["reason"]))?;
    }
    for k in r["kept"].as_array().into_iter().flatten() {
        writeln!(out, "kept    {}  {}  {}", text(&k["kind"]), text(&k["id"]), text(&k["why"]))?;
    }
    let (freed, compactable) = (r["reclaimable_bytes"].as_u64().unwrap_or(0), r["compactable_bytes"].as_u64().unwrap_or(0));
    writeln!(
        out,
        "would free {}{}",
        size(freed),
        if compactable > 0 { format!(", and about {} more by compacting", size(compactable)) } else { String::new() }
    )?;
    if let Some(d) = r["device_bytes"].as_u64().filter(|d| *d > 0) {
        writeln!(out, "devices listed take {} (deleted only by name: --device NAME)", size(d))?;
    }
    if let Some(n) = r["next"].as_str() {
        writeln!(out, "{n}")?;
    }
    writeln!(
        out,
        "plan token: {}  (simee tooling clean --plan-token {} with the same flags runs it)",
        text(&r["plan_token"]),
        text(&r["plan_token"])
    )?;
    if let Some(p) = r["policy_note"].as_str() {
        writeln!(out, "note: {p}")?;
    }
    Ok(())
}

fn print_clean_results(r: &Value, out: &mut dyn Write) -> Result<()> {
    for i in r["results"].as_array().into_iter().flatten() {
        let freed = i["freed_bytes"].as_u64().map_or(String::new(), |b| format!("  freed {}", size(b)));
        let why = i["reason"].as_str().map_or(String::new(), |w| format!("  {w}"));
        writeln!(out, "{:<19} {} {}{freed}{why}", text(&i["status"]), text(&i["kind"]), text(&i["id"]))?;
    }
    writeln!(out, "freed {}", size(r["freed_bytes"].as_u64().unwrap_or(0)))?;
    Ok(())
}

/// Runs `method` (stage, apply or rollback). Without `--yes` the first call changes nothing the
/// policy asks about; what it says needs a person's yes is shown, asked, and then done with
/// `confirm: true` for just those packages.
fn change(
    method: &str,
    mut params: Value,
    yes: bool,
    json: bool,
    call: &mut dyn FnMut(&str, Value) -> Result<Value>,
    out: &mut dyn Write,
    ask: Ask,
) -> Result<()> {
    params["confirm"] = json!(yes);
    let mut r = call(method, params.clone())?;
    let pending: Vec<&Value> = r["results"].as_array().into_iter().flatten().filter(|i| i["status"] == "needs_confirmation").collect();
    if !yes && !pending.is_empty() {
        let lines: Vec<String> =
            pending.iter().map(|i| format!("{}: {} ({})", text(&i["id"]), text(&i["would"]), text(&i["reason"]))).collect();
        let ids: Vec<Value> = pending.iter().map(|i| i["id"].clone()).collect();
        // What the first call did without asking stays in the output.
        let done: Vec<Value> =
            r["results"].as_array().into_iter().flatten().filter(|i| i["status"] != "needs_confirmation").cloned().collect();
        agree(ask, &format!("{}\nGo ahead?", lines.join("\n")), "this change")?;
        params["confirm"] = json!(true);
        if method != "tooling_rollback" {
            params["items"] = json!(ids);
        }
        r = call(method, params.clone())?;
        if let Some(results) = r["results"].as_array_mut() {
            results.splice(0..0, done);
        }
    }
    if matches!(method, "tooling_install" | "tooling_stage") {
        r = license::accept(method, r, &mut params, yes, call, ask)?;
    }
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else {
        print_change(&r, out)?;
    }
    any_failed(&r)
}

/// An error naming the items that `failed`, so the process exits non-zero after printing them.
fn any_failed(r: &Value) -> Result<()> {
    let failed: Vec<String> = r["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["status"] == "failed")
        .map(|i| text(if i["id"].is_null() { &i["image"] } else { &i["id"] }))
        .collect();
    if failed.is_empty() { Ok(()) } else { Err(anyhow::anyhow!("failed: {}", failed.join(", "))) }
}

/// The results of `r` with `status`, as the `image` names the call took.
fn images_with(r: &Value, status: &str) -> Vec<Value> {
    r["results"].as_array().into_iter().flatten().filter(|i| i["status"] == status).map(|i| i["image"].clone()).collect()
}

/// `r`'s results, the first call's that this call didn't redo first.
fn keep_done(r: &mut Value, first: &Value, redone: &[Value]) {
    let done: Vec<Value> = first["results"].as_array().into_iter().flatten().filter(|i| !redone.contains(&i["image"])).cloned().collect();
    if let Some(results) = r["results"].as_array_mut() {
        results.splice(0..0, done);
    }
}

fn images(a: ImagesArgs, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, ask: Ask) -> Result<()> {
    let ImagesArgs { action, images, channel, dry_run, run, yes, accept_android_sdk_license, json } = a;
    let mut params = json!({"action": action, "images": (!images.is_empty()).then_some(&images), "channel": channel});
    let r = match action.as_str() {
        "install" => {
            params["dry_run"] = json!(dry_run);
            params["confirm"] = json!(yes);
            license::param(&mut params, accept_android_sdk_license);
            let mut r = call("tooling_images", params.clone())?;
            let pending = images_with(&r, "needs_confirmation");
            if !yes && !pending.is_empty() {
                let lines: Vec<String> = r["results"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|i| i["status"] == "needs_confirmation")
                    .map(|i| format!("{}: {} ({})", text(&i["image"]), text(&i["would"]), text(&i["reason"])))
                    .collect();
                agree(ask, &format!("{}\nGo ahead?", lines.join("\n")), "this change")?;
                params["confirm"] = json!(true);
                params["images"] = json!(pending);
                let first = r;
                r = call("tooling_images", params.clone())?;
                keep_done(&mut r, &first, &pending);
            }
            if license::ask_for(&r, yes, ask)? {
                let waiting = images_with(&r, "needs_license");
                params["accept_android_sdk_license"] = json!(true);
                params["images"] = json!(waiting);
                let first = r;
                r = call("tooling_images", params.clone())?;
                keep_done(&mut r, &first, &waiting);
            }
            r
        }
        "remove" => {
            params["dry_run"] = json!(true);
            let plan = call("tooling_images", params.clone())?;
            if !run || images_with(&plan, "would_remove").is_empty() {
                plan
            } else {
                if !yes {
                    let names: Vec<String> = images_with(&plan, "would_remove").iter().map(text).collect();
                    agree(ask, &format!("Remove the system images {} from the SDK?", names.join(", ")), "removing images")?;
                }
                params["dry_run"] = json!(false);
                params["plan_token"] = plan["plan_token"].clone();
                params["confirm"] = json!(true);
                call("tooling_images", params)?
            }
        }
        _ => call("tooling_images", params)?,
    };
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else {
        print_images(&r, out)?;
    }
    any_failed(&r)
}

fn print_images(r: &Value, out: &mut dyn Write) -> Result<()> {
    if r["action"] == "list" {
        let images = r["images"].as_array().map(Vec::as_slice).unwrap_or_default();
        if images.is_empty() {
            writeln!(out, "no system images installed")?;
        }
        // A name longer than the usual column widens it, so the sizes still line up.
        let width = images.iter().map(|i| i["name"].as_str().unwrap_or("?").chars().count()).max().unwrap_or(0).max(24);
        for i in images {
            let name = i["name"].as_str().unwrap_or("?");
            let by: Vec<String> = i["used_by"].as_array().into_iter().flatten().map(text).collect();
            let used = if by.is_empty() { "unused".to_owned() } else { format!("used by {}", by.join(", ")) };
            writeln!(
                out,
                "{name:<width$} {:>9}  {used}  ({})",
                i["bytes"].as_u64().map_or_else(|| "?".to_owned(), size),
                text(&i["package"])
            )?;
        }
        if let Some(wanted) = r["project"]["images"].as_array() {
            writeln!(out, "project {}:", text(&r["project"]["file"]))?;
            for w in wanted {
                let state = match (w["installed"].as_bool(), w["error"].as_str()) {
                    (Some(true), _) => "installed",
                    (Some(false), _) => "missing (`simee tooling images install`)",
                    (None, Some(e)) => e,
                    (None, None) => "?",
                };
                writeln!(out, "  {:<22} {state}", text(&w["name"]))?;
            }
        }
        if let Some(e) = r["project_error"].as_str() {
            writeln!(out, "project file: {e}")?;
        }
        return Ok(());
    }
    for i in r["results"].as_array().map(Vec::as_slice).unwrap_or_default() {
        let detail = i["reason"].as_str().map(|d| format!(" ({d})")).unwrap_or_default();
        writeln!(out, "{}: {}{detail}", text(&i["image"]), text(&i["status"]))?;
    }
    if r["action"] == "remove" && r["dry_run"] == true {
        let any = r["results"].as_array().into_iter().flatten().any(|i| i["status"] == "would_remove");
        writeln!(out, "{}", if any { "repeat with --run to remove what would_remove" } else { "nothing to remove" })?;
    } else if let Some(n) = r["note"].as_str() {
        writeln!(out, "{n}")?;
    }
    Ok(())
}

fn print_change(r: &Value, out: &mut dyn Write) -> Result<()> {
    print_scope(r, out)?;
    let results = r["results"].as_array().map(Vec::as_slice).unwrap_or_default();
    if results.is_empty() {
        writeln!(out, "{}", r["note"].as_str().unwrap_or("nothing to do"))?;
    }
    for i in results {
        let detail = match i["status"].as_str() {
            Some("staged") => format!("r{} staged ({})", text(&i["revision"]), size(i["bytes"].as_u64().unwrap_or(0))),
            Some("stored") => format!("r{}, nothing downloaded", text(&i["revision"])),
            Some("applied" | "rolled_back") => format!("{} -> {}", text(&i["from"]), text(&i["to"])),
            _ => i["reason"].as_str().unwrap_or_default().to_owned(),
        };
        writeln!(out, "{:<19} {}  {detail}", text(&i["status"]), text(&i["id"]))?;
        if let Some(w) = i["warning"].as_str() {
            writeln!(out, "{:<19} warning: {w}", "")?;
        }
        // An iOS runtime: what served it, and why the sources before that one didn't.
        let served = matches!(i["status"].as_str(), Some("staged" | "installed"));
        if let Some(source) = i["source"].as_str().filter(|_| served) {
            let object = i["object"].as_str().map(|o| format!(", {o}")).unwrap_or_default();
            writeln!(out, "{:<19} source: {source}{object}", "")?;
        }
        for why in i["native_skipped"].as_array().into_iter().flatten() {
            writeln!(out, "{:<19} not used: {}", "", text(why))?;
        }
        // Whether it is in the shared cache now.
        let fill = &i["cache_fill"];
        if fill["stored"] == true {
            let at = fill["object"].as_str().or_else(|| fill["dir"].as_str()).unwrap_or("the cache");
            let already = if fill["was_there"] == true { " already" } else { "" };
            let from = fill["from"].as_str().map(|f| format!(" (from the {f})")).unwrap_or_default();
            writeln!(out, "{:<19} in the cache{already}: {at}{from}", "")?;
            if let Some(n) = fill["note"].as_str() {
                writeln!(out, "{:<19} note: {n}", "")?;
            }
        } else if let Some(why) = fill["reason"].as_str().filter(|_| fill["reason"] != i["reason"]) {
            writeln!(out, "{:<19} not stored in the cache: {why}", "")?;
        }
        if let Some(by) = i["in_use_by"].as_array().filter(|b| !b.is_empty()) {
            writeln!(out, "{:<19} in use by {}", "", by.iter().map(text).collect::<Vec<_>>().join(", "))?;
        }
        for n in i["notes"].as_array().into_iter().flatten() {
            writeln!(out, "{:<19} note: {}", "", text(n))?;
        }
        if let Some(hint) = i["hint"].as_str().or_else(|| i["undo"].as_str()).or_else(|| i["next"].as_str()) {
            writeln!(out, "{:<19} {hint}", "")?;
        }
    }
    if let Some(p) = r["policy_note"].as_str() {
        writeln!(out, "note: {p}")?;
    }
    Ok(())
}

/// A person's yes to `question`, or an error saying why not.
fn agree(ask: Ask, question: &str, what: &str) -> Result<()> {
    match ask(question)? {
        Some(true) => Ok(()),
        Some(false) => anyhow::bail!("not changed"),
        None => anyhow::bail!("{what} needs a person's yes: run it in a terminal, or pass --yes"),
    }
}

fn policy(a: PolicyArgs, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, ask: Ask) -> Result<()> {
    let PolicyArgs { download, apply, delete, window, lock, snapshot_lock, yes, json } = a;
    // The server resolves nothing against its own directory: a relative path is this shell's.
    let lock =
        lock.map(|l| std::path::absolute(&l).map(|p| p.display().to_string()).with_context(|| format!("lock path '{l}'"))).transpose()?;
    let params =
        json!({"download": download, "apply": apply, "delete": delete, "window": window, "lock": lock, "snapshot_lock": snapshot_lock});
    if sim_api::policy_loosens(&params) && !yes {
        agree(
            ask,
            "Loosen the approval policy? Anything but `never` per class, a window, a lock file or a snapshot of one lets updates or \
             cleanup run with less asking: with a lock file naming exact revisions, `auto` runs them without asking anyone.",
            "loosening the policy",
        )?;
    }
    let r = call("tooling_policy", params)?;
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        return Ok(());
    }
    print_policy(&r, out)
}

fn print_policy(r: &Value, out: &mut dyn Write) -> Result<()> {
    for n in r["notes"].as_array().into_iter().flatten() {
        writeln!(out, "{}", text(n))?;
    }
    for class in ["download", "apply", "delete"] {
        let (set, now) = (text(&r["policy"][class]), text(&r["effective"][class]));
        if set == now {
            writeln!(out, "{class:<9}{set}")?;
        } else {
            writeln!(out, "{class:<9}{set} (asks: no usable lock file)")?;
        }
    }
    writeln!(out, "{:<9}{}", "window", r["policy"]["window"].as_str().unwrap_or("none"))?;
    let lock = &r["lock"];
    match (lock["packages"].as_u64(), lock["error"].as_str()) {
        (Some(n), _) => writeln!(out, "{:<9}{} ({n} packages)", "lock", text(&lock["path"]))?,
        (None, Some(e)) => writeln!(out, "{:<9}{e}", "lock")?,
        (None, None) => writeln!(out, "{:<9}none at {} (`simee tooling policy --snapshot-lock` writes one)", "lock", text(&lock["path"]))?,
    }
    for d in lock["drift"].as_array().into_iter().flatten() {
        let have = d["installed"].as_str().map_or_else(|| "not installed".to_owned(), |v| format!("installed {v}"));
        writeln!(out, "drift    {}  locked {}  {have}", text(&d["id"]), text(&d["locked"]))?;
    }
    print_pins(&r["pins"], out)?;
    for k in ["state_error", "window_error", "note"] {
        if let Some(n) = r[k].as_str() {
            writeln!(out, "{k}: {n}")?;
        }
    }
    Ok(())
}

/// One line a package: `id  installed -> newest (channel, size)  status`, then what the manifests
/// were and how old.
fn print_check(r: &Value, out: &mut dyn Write) -> Result<()> {
    let empty = Vec::new();
    for i in r["items"].as_array().unwrap_or(&empty) {
        let (id, have) = (text(&i["id"]), i["installed"].as_str().unwrap_or("unknown revision"));
        let newest = i["newest"]["revision"].as_str();
        let line = match (i["status"].as_str(), newest) {
            (Some("update"), Some(n)) => {
                let bytes = i["newest"]["archive_bytes"].as_u64().map_or(String::new(), |b| format!(", {}", size(b)));
                format!("{id}  {have} -> {n} ({}{bytes})  update available", text(&i["newest"]["channel"]))
            }
            (Some("up_to_date"), _) if r["stale"] == true => {
                format!("{id}  {have}  up to date as of the old manifests ({})", text(&i["channel"]))
            }
            (Some("up_to_date"), _) => format!("{id}  {have}  up to date ({})", text(&i["channel"])),
            (Some("ahead"), Some(n)) => format!("{id}  {have}  newer than {n} in {}: not downgraded", text(&i["channel"])),
            _ => format!("{id}  {have}  unknown: {}", i["reason"].as_str().unwrap_or("no reason given")),
        };
        let pinned = if i["pinned"] == true { "  pinned" } else { "" };
        let from = match i["channel_from"].as_str() {
            Some("install") => "installed from",
            Some(_) => "channel setting: --channel, else stable",
            None => "",
        };
        let channel = if from.is_empty() { String::new() } else { format!("  channel: {} ({from})", text(&i["channel"])) };
        writeln!(out, "{line}{channel}{pinned}")?;
    }
    let n = r["updates"].as_u64().unwrap_or(0);
    writeln!(out, "{n} update{} available", if n == 1 { "" } else { "s" })?;
    if r["stale"] == true {
        writeln!(out, "stale: {}", r["stale_reason"].as_str().unwrap_or("the manifests are old"))?;
    }
    for e in r["errors"].as_array().unwrap_or(&empty) {
        writeln!(out, "error: {}", text(e))?;
    }
    if let Some(note) = r["note"].as_str() {
        writeln!(out, "note: {note}")?;
    }
    Ok(())
}

/// The Apple check: one line an Xcode and an OS's runtimes, then each SDK pairing that isn't the
/// SDK's own build.
fn print_apple_check(r: &Value, out: &mut dyn Write) -> Result<()> {
    if let Some(e) = r["error"].as_str() {
        return Ok(writeln!(out, "apple: {e}")?);
    }
    print_scope(r, out)?;
    let empty = Vec::new();
    for i in r["items"].as_array().unwrap_or(&empty) {
        let (id, have) = (text(&i["id"]), i["installed"].as_str().unwrap_or("?"));
        let newest = i["newest"]["version"].as_str().unwrap_or("?");
        let line = match i["status"].as_str() {
            Some("update") => format!("{id}  {have} -> {newest}  update available"),
            Some("up_to_date") => format!("{id}  {have}  up to date"),
            Some("ahead") => format!("{id}  {have}  newer than {newest}: not downgraded"),
            _ => format!("{id}  {have}  unknown: {}", i["reason"].as_str().unwrap_or("no reason given")),
        };
        writeln!(out, "{line}")?;
    }
    for m in r["matches"].as_array().unwrap_or(&empty).iter().filter(|m| m["status"] != "match") {
        print_match(m, out)?;
    }
    let (n, m) = (r["updates"].as_u64().unwrap_or(0), r["mismatches"].as_u64().unwrap_or(0));
    writeln!(out, "apple: {n} update{} available, {m} SDK{} paired with a missing runtime", plural(n), plural(m))?;
    for note in ["note", "published_unknown"].iter().filter_map(|k| r[*k].as_str()) {
        writeln!(out, "note: {note}")?;
    }
    Ok(())
}

fn plural(n: u64) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn print_match(m: &Value, out: &mut dyn Write) -> Result<()> {
    writeln!(out, "{} {}  {}: {}", text(&m["xcode"]), text(&m["sdk"]), text(&m["status"]), m["reason"].as_str().unwrap_or(""))?;
    if let Some(fix) = m["fix"].as_str() {
        writeln!(out, "  fix: {fix}")?;
    }
    Ok(())
}

/// The Apple inventory: one line an item, the device sets, the SDK pairings that aren't the SDK's
/// own build, and the total.
fn print_apple_inventory(r: &Value, out: &mut dyn Write) -> Result<()> {
    if let Some(e) = r["error"].as_str() {
        return Ok(writeln!(out, "apple: {e}")?);
    }
    print_scope(r, out)?;
    let empty = Vec::new();
    for i in r["items"].as_array().unwrap_or(&empty) {
        let mut line = item_line(i);
        if i["kind"] == "sim_runtime" {
            line = format!("{line}  {} devices", i["devices"].as_u64().unwrap_or(0));
        } else if i["kind"] == "sim_device" {
            let runtime = text(&i["runtime"]);
            line = format!("{line}  \"{}\" on {}", text(&i["name"]), runtime.rsplit('.').next().unwrap_or(&runtime));
        }
        writeln!(out, "{line}")?;
    }
    for set in r["device_sets"].as_array().unwrap_or(&empty) {
        let state = match (set["exists"].as_bool(), set["devices"].as_u64()) {
            (Some(false), _) => "missing".to_owned(),
            (_, Some(n)) => format!("{n} devices"),
            _ => set["error"].as_str().unwrap_or("not listed").to_owned(),
        };
        writeln!(out, "device set {} ({state})", text(&set["path"]))?;
    }
    for m in r["mismatches"].as_array().unwrap_or(&empty) {
        print_match(m, out)?;
    }
    for h in r["helpers"].as_array().unwrap_or(&empty) {
        let found = match (h["path"].as_str(), h["version"].as_str()) {
            (Some(p), Some(v)) => format!("{v} at {p}"),
            (Some(p), None) => p.to_owned(),
            _ => "not installed".to_owned(),
        };
        writeln!(out, "helper {}  {found}  ({})", text(&h["name"]), text(&h["for"]))?;
    }
    for e in r["errors"].as_array().unwrap_or(&empty) {
        writeln!(out, "error: {}", text(e))?;
    }
    if let Some(b) = r["bytes"].as_u64() {
        writeln!(out, "apple total on disk: {}", size(b))?;
    }
    Ok(())
}

fn print_sdk(r: &Value, changed_asked: bool, out: &mut dyn Write) -> Result<()> {
    if changed_asked {
        let verb = if r["setting"].is_object() { "saved" } else { "cleared" };
        let what = if r["changed"] == true { verb.to_owned() } else { format!("already {verb}; nothing changed") };
        writeln!(out, "{what}")?;
    }
    match r["setting"]["path"].as_str() {
        Some(dir) => writeln!(out, "setting {dir}{}", if r["setting"]["exists"] == true { "" } else { " (missing: passed over)" })?,
        None => writeln!(out, "setting none")?,
    }
    if let Some(why) = r["unreadable"].as_str() {
        writeln!(out, "         unreadable: {why}")?;
    }
    match r["sdk_root"].as_str() {
        Some(dir) => writeln!(out, "in use  {dir} ({})", text(&r["source"]))?,
        None => writeln!(out, "in use  none")?,
    }
    for w in r["warnings"].as_array().into_iter().flatten() {
        writeln!(out, "warning: {}", text(w))?;
    }
    if let Some(note) = r["note"].as_str() {
        writeln!(out, "note: {note}")?;
    }
    Ok(())
}

fn print_prepare(r: &Value, out: &mut dyn Write) -> Result<()> {
    let known = |v: &Value, yes: &str, no: &str| match v.as_bool() {
        Some(true) => yes.to_owned(),
        Some(false) => no.to_owned(),
        None => "unknown: it couldn't be asked".to_owned(),
    };
    let l = &r["license"];
    writeln!(out, "Xcode         {}", text(&r["app"]))?;
    let id = l["license_id"].as_str().unwrap_or("version unknown");
    writeln!(out, "license       {} ({id}): {}", text(&l["name"]), known(&l["accepted"], "accepted", "not accepted"))?;
    writeln!(out, "first launch  {}", known(&r["first_launch_done"], "done", "not done"))?;
    let steps = r["steps"].as_array().map(Vec::as_slice).unwrap_or_default();
    for s in steps {
        writeln!(out, "needs root    {}", text(&s["what"]))?;
    }
    if steps.is_empty() {
        writeln!(out, "nothing needs root")?;
    } else if r["script"].is_null() {
        writeln!(out, "no script: {}", text(&r["next"]))?;
    } else {
        writeln!(
            out,
            "`simee tooling xcode prepare --print` prints these as a script; with {} it accepts the agreement above (its text: {})\n{}",
            text(&r["accept_flag"]),
            text(&l["text"]),
            text(&r["next"])
        )?;
    }
    Ok(())
}

fn print_xcode_action(r: &Value, out: &mut dyn Write) -> Result<()> {
    if r["prepare"] == "plan" {
        return print_prepare(r, out);
    }
    if r["action"] == "install" {
        return print_install(r, out);
    }
    if r["removed"].is_boolean() {
        let app = text(&r["app"]);
        match (r["removed"] == true, r["dry_run"] == true) {
            (true, _) => writeln!(out, "moved {app} to {}", text(&r["trashed_to"]))?,
            (false, true) => writeln!(out, "{app} can be removed (dry run: nothing moved)")?,
            (false, false) => writeln!(out, "{app} was not removed")?,
        }
        return Ok(());
    }
    writeln!(out, "installed")?;
    for x in r["installed"].as_array().into_iter().flatten() {
        let state = if x["removable"] == true {
            "removable".to_owned()
        } else {
            x["blocked_by"].as_array().into_iter().flatten().filter_map(|b| b["why"].as_str()).collect::<Vec<_>>().join(", ")
        };
        writeln!(
            out,
            "  {:<8} {}  [{state}]",
            x["version"].as_str().unwrap_or("?"),
            x["app"].as_str().unwrap_or_else(|| x["dir"].as_str().unwrap_or("?"))
        )?;
    }
    for f in r["unreadable_pins"].as_array().into_iter().flatten() {
        writeln!(out, "  warning: pin file can't be read: {}", text(f))?;
    }
    match r["available"].as_array() {
        Some(list) => {
            writeln!(out, "available ({}, {})", text(&r["source"]), text(&r["origin"]))?;
            for a in list {
                let mark = if a["installed"] == true { "  (installed)" } else { "" };
                writeln!(out, "  {:<26} {:<8} {}{mark}", text(&a["name"]), text(&a["build"]), a["date"].as_str().unwrap_or(""))?;
            }
        }
        None => writeln!(out, "available: {}", text(&r["available_error"]))?,
    }
    Ok(())
}

/// Where a person sees how far a call is: one line, rewritten in place, on a terminal's stderr.
pub type Status = std::rc::Rc<std::cell::RefCell<dyn Write>>;

/// Runs `call`, saying on `status` what it does now; the line is gone when it ends.
pub fn told(status: &Status, call: impl FnOnce() -> Result<Value>) -> Result<Value> {
    fn show(status: &Status, line: &str) {
        let mut w = status.borrow_mut();
        let _ = write!(w, "\r\x1b[2K{line}");
        let _ = w.flush();
    }
    let theirs = status.clone();
    let hooks = sim_api::CallHooks {
        canceled: Box::new(|| false),
        progress: Box::new(move |p: &sim_api::Progress| show(&theirs, &p.message.chars().take(110).collect::<String>())),
    };
    let r = sim_api::with_call_hooks(hooks, call);
    show(status, "");
    r
}

fn print_install(r: &Value, out: &mut dyn Write) -> Result<()> {
    if let Some(what) = r["status"].as_str().filter(|s| s.starts_with("needs_")) {
        writeln!(out, "Xcode {} isn't installed yet ({}): {}", text(&r["version"]), what.replace('_', " "), text(&r["next"]))?;
        return Ok(());
    }
    let (app, version) = (text(&r["app"]), text(&r["version"]));
    if r["status"] == "already_installed" {
        writeln!(out, "Xcode {version} is already installed: {app}")?;
    } else {
        writeln!(out, "installed Xcode {version} ({}) in {app}", text(&r["build"]))?;
        if let Some(by) = r["installed_by"].as_str() {
            writeln!(out, "by      {by}")?;
        } else {
            let digest = match (r["pinned"] == true, r["digest_file"].as_str()) {
                (true, Some(file)) => format!("as {file} has it"),
                (true, None) => "as given".to_owned(),
                (false, _) => "not compared: give --xip-sha256 to pin it".to_owned(),
            };
            writeln!(out, "sha256  {} ({digest})", text(&r["sha256"]))?;
            writeln!(out, "reader  {}", text(&r["backend_used"]))?;
        }
        if let Some(why) = r["fallback_reason"].as_str() {
            writeln!(out, "        simee's own reader doesn't read it: {why}")?;
        }
        if r["release_checked"] == false {
            let list = "`simee tooling xcode list --refresh`";
            writeln!(
                out,
                "warning: the build isn't in the releases this host knows, so it may be a release candidate: {list} fetches them"
            )?;
        }
        if let Some(dir) = r["leftover"].as_str() {
            writeln!(out, "warning: {dir} couldn't be removed: delete it, or the next install tries again")?;
        }
    }
    if let Some(dir) = r["simee_pin"].as_str() {
        writeln!(out, "pinned  {dir}")?;
    }
    if let Some(e) = r["pin_error"].as_str() {
        writeln!(out, "warning: not pinned: {e}")?;
    }
    writeln!(out, "left    {}", text(&r["next"]))?;
    if let Some(note) = r["note"].as_str() {
        writeln!(out, "note    {note}")?;
    }
    Ok(())
}

fn print_xcode(r: &Value, changed_asked: bool, out: &mut dyn Write) -> Result<()> {
    if changed_asked {
        let verb = if r["pin"].is_object() { "pinned" } else { "unpinned" };
        let what = if r["changed"] == true { verb.to_owned() } else { format!("already {verb}; nothing changed") };
        writeln!(out, "{what}")?;
    }
    match r["pin"]["dir"].as_str() {
        Some(dir) => {
            let state = match (r["pin"]["exists"] == true, r["pin"]["simulator_kit"] == true) {
                (false, _) => " (missing: passed over)",
                (true, false) => " (no SimulatorKit: passed over)",
                _ => "",
            };
            writeln!(out, "pin     {dir}{state}")?;
        }
        None => writeln!(out, "pin     none")?,
    }
    match r["in_use"]["dir"].as_str() {
        Some(dir) => writeln!(out, "in use  {dir} ({})", text(&r["in_use"]["source"]))?,
        None => writeln!(out, "in use  none: {}", text(&r["in_use"]["error"]))?,
    }
    if let Some(reason) = r["in_use"]["reason"].as_str() {
        writeln!(out, "why     {reason}")?;
    }
    for x in r["installed"].as_array().into_iter().flatten() {
        let version = x["version"].as_str().unwrap_or("?");
        let kit = if x["simulator_kit"] == true { "" } else { "  (no SimulatorKit)" };
        writeln!(out, "        {version:<8} {}{kit}", text(&x["dir"]))?;
    }
    if let Some(note) = r["note"].as_str() {
        writeln!(out, "note: {note}")?;
    }
    Ok(())
}

fn print_pins(pins: &Value, out: &mut dyn Write) -> Result<()> {
    let pins: Vec<String> = pins.as_array().into_iter().flatten().map(text).collect();
    if pins.is_empty() {
        writeln!(out, "no pins")?;
    }
    for p in pins {
        writeln!(out, "pinned   {p}")?;
    }
    Ok(())
}

fn print_inventory(r: &Value, missing: bool, out: &mut dyn Write) -> Result<()> {
    let empty = Vec::new();
    // `use unknown` follows the unidentified emulators, not `stock_emulators_running`, which also
    // counts an advertised one (whose AVD and images are known).
    if r["unidentified_emulators_running"] == true {
        writeln!(out, "a stock emulator is running: images nothing here claims show `use unknown`")?;
    }
    for i in r["items"].as_array().unwrap_or(&empty) {
        writeln!(out, "{}", item_line(i))?;
    }
    let (gone, present): (Vec<&Value>, Vec<&Value>) =
        r["avd_homes"].as_array().unwrap_or(&empty).iter().partition(|h| h["exists"] == false);
    for h in present {
        writeln!(out, "AVD home {}", text(&h["path"]))?;
    }
    if missing {
        for h in &gone {
            writeln!(out, "AVD home {} (missing)", text(&h["path"]))?;
        }
    } else if !gone.is_empty() {
        let n = gone.len();
        let (noun, verb) = if n == 1 { ("home", "is") } else { ("homes", "are") };
        writeln!(out, "{n} AVD {noun} recorded earlier {verb} gone (`simee tooling list --missing` lists them)")?;
    }
    if let Some(sdk) = r["sdk_root"].as_str() {
        writeln!(out, "SDK {sdk}")?;
    }
    if let Some(note) = r["note"].as_str() {
        writeln!(out, "note: {note}")?;
    }
    if let Some(note) = r["registry_note"].as_str() {
        writeln!(out, "registry: {note}")?;
    }
    if let Some(b) = r["bytes"].as_u64() {
        let unreferenced: u64 = r["items"]
            .as_array()
            .unwrap_or(&empty)
            .iter()
            .filter(|i| matches!(i["kind"].as_str(), Some("system_image" | "orphan_avd_dir")))
            .filter(|i| i["in_use"] == false)
            .filter(|i| i["referenced_by"].as_array().is_none_or(Vec::is_empty))
            .filter_map(|i| i["bytes"].as_u64())
            .sum();
        // Goldens are left out (nothing records what uses one) and so are images of unknown use:
        // the total is what can be reclaimed for sure, not an upper bound.
        writeln!(
            out,
            "total on disk: {}, of which unreferenced {} (idle images and orphan AVD directories; goldens and images of unknown use aren't counted)",
            size(b),
            size(unreferenced)
        )?;
    }
    Ok(())
}

/// `kind  id  rev R  SIZE  in use (who)|idle|use unknown  N refs|unreferenced  [loaded] [not managed]`.
fn item_line(i: &Value) -> String {
    if i["kind"] == "ffmpeg" {
        // The host's own install: found (where, which version) or missing, never in use or managed.
        let state = match (i["found"].as_bool(), i["usable"].as_bool()) {
            (Some(true), Some(true)) => "usable",
            (Some(true), _) => "lacks an encoder",
            _ => "missing (recordings stay H.264)",
        };
        let mut parts = vec!["ffmpeg".to_owned(), state.to_owned()];
        if let Some(rev) = i["revision"].as_str() {
            parts.push(format!("rev {rev}"));
        }
        if let Some(path) = i["path"].as_str().filter(|p| !p.is_empty()) {
            parts.push(path.to_owned());
        }
        return parts.join("  ");
    }
    let mut parts = vec![text(&i["kind"]), text(&i["id"])];
    if let Some(rev) = i["revision"].as_str() {
        parts.push(format!("rev {rev}"));
    }
    if let Some(b) = i["bytes"].as_u64() {
        parts.push(size(b));
    }
    parts.push(match i["in_use"].as_bool() {
        Some(true) => {
            let by: Vec<String> = i["in_use_by"].as_array().map(|a| a.iter().map(text).collect()).unwrap_or_default();
            if by.is_empty() { "in use".into() } else { format!("in use ({})", by.join(", ")) }
        }
        Some(false) => "idle".into(),
        None => "use unknown".into(),
    });
    let refs = i["referenced_by"].as_array().map_or(0, Vec::len);
    if matches!(i["kind"].as_str(), Some("system_image" | "golden")) || refs > 0 {
        parts.push(if refs == 0 { "unreferenced".into() } else { format!("{refs} refs") });
    }
    if i["loaded"] == true {
        parts.push("loaded".into());
    }
    if i["kind"] == "orphan_avd_dir" && i["empty"] == true {
        parts.push("empty".into());
    }
    if i["kind"] == "sdk_emulator" {
        parts.push("not managed".into());
    }
    parts.join("  ")
}

/// Bytes in decimal units, as `du -h --si` and Finder print them.
pub fn size(b: u64) -> String {
    match b {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b if b >= 1_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        b if b >= 1_000 => format!("{:.1} kB", b as f64 / 1e3),
        b => format!("{b} B"),
    }
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printed(cmd: ToolingCmd, reply: Value) -> (String, Vec<(String, Value)>) {
        let mut calls = Vec::new();
        let mut out = Vec::new();
        run(
            cmd,
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(reply.clone())
            },
            &mut out,
            &mut |_| panic!("nothing here asks"),
        )
        .expect("run");
        (String::from_utf8(out).expect("utf8"), calls)
    }

    fn setup_plan_reply() -> Value {
        json!({"platform": "ios", "plan_token": "0123456789abcdef", "notes": [],
            "detected": {"helpers": [{"name": "brew", "path": "/opt/homebrew/bin/brew", "version": "7.0.18", "for": "Homebrew"}]},
            "target": {"app": "/Applications/Xcode-27.2.0.app", "installed": true, "why": "the Xcode simee uses"},
            "steps": [{"id": "license", "what": "accept it", "command": "sudo /x/xcodebuild -license accept"}],
            "licenses": [{"name": "Xcode and Apple SDKs Agreement", "license_id": "EA2002", "covers": "Xcode", "step": "license"}]})
    }

    #[test]
    fn setup_asks_once_with_the_licenses_then_runs_the_plans_token() {
        let mut calls = Vec::new();
        let mut asked = Vec::new();
        let mut out = Vec::new();
        let args = SetupArgs {
            xcode: None,
            runtimes: vec!["tvOS".into()],
            os: vec![],
            select: false,
            try_sudo: false,
            backend: None,
            xip_sha256: None,
            platform: None,
            api: None,
            tag: None,
            accept_android_sdk_license: false,
            plan: false,
            plan_token: None,
            json: false,
        };
        run(
            ToolingCmd::Setup(args),
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(if m == "tooling_setup_plan" {
                    setup_plan_reply()
                } else {
                    json!({"results": [{"command": "sudo /x/xcodebuild -license accept", "status": "done"}], "log": "/s/setup.jsonl",
                        "licenses_accepted": [{"name": "Xcode and Apple SDKs Agreement", "license_id": "EA2002", "xcode": "/Applications/Xcode-27.2.0.app"}]})
                })
            },
            &mut out,
            &mut |q| {
                asked.push(q.to_owned());
                Ok(Some(true))
            },
        )
        .expect("run");
        assert_eq!(asked, ["Run this command and accept the Xcode and Apple SDKs Agreement?"]);
        assert_eq!(
            calls[1],
            ("tooling_setup".to_owned(), json!({"xcode": null, "select": false, "runtimes": ["tvOS"], "plan_token": "0123456789abcdef"}))
        );
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("$ sudo /x/xcodebuild -license accept"), "{text}");
        assert!(text.contains("accepted Xcode and Apple SDKs Agreement (EA2002)"), "{text}");
    }

    #[test]
    fn setup_json_without_plan_or_token_is_refused_before_anything_is_asked() {
        let args = SetupArgs {
            xcode: None,
            runtimes: Vec::new(),
            os: vec![],
            select: false,
            try_sudo: false,
            backend: None,
            xip_sha256: None,
            platform: None,
            api: None,
            tag: None,
            accept_android_sdk_license: false,
            plan: false,
            plan_token: None,
            json: true,
        };
        let e =
            run(ToolingCmd::Setup(args), &mut |m, _| panic!("{m} called"), &mut Vec::new(), &mut |_| panic!("asked")).expect_err("refused");
        assert!(e.to_string().contains("`--json` needs `--plan`"), "{e}");
        // `--json --plan` prints the plan and asks nothing.
        let args = SetupArgs {
            xcode: None,
            runtimes: Vec::new(),
            os: vec![],
            select: false,
            try_sudo: false,
            backend: None,
            xip_sha256: None,
            platform: None,
            api: None,
            tag: None,
            accept_android_sdk_license: false,
            plan: true,
            plan_token: None,
            json: true,
        };
        let (text, calls) = printed(ToolingCmd::Setup(args), setup_plan_reply());
        assert_eq!(calls.len(), 1);
        assert!(text.contains("\"plan_token\": \"0123456789abcdef\""), "{text}");
    }

    /// `--platform android` plans Android's setup, asks once naming the UAC prompt, and prints the
    /// restart stop the run ends on.
    #[test]
    fn android_setup_names_the_prompt_and_the_restart() {
        let mut calls = Vec::new();
        let mut asked = Vec::new();
        let mut out = Vec::new();
        let args = SetupArgs {
            xcode: None,
            runtimes: Vec::new(),
            os: vec![],
            select: false,
            try_sudo: false,
            backend: None,
            xip_sha256: None,
            platform: Some("android".into()),
            api: Some("36".into()),
            tag: None,
            accept_android_sdk_license: false,
            plan: false,
            plan_token: None,
            json: false,
        };
        run(
            ToolingCmd::Setup(args),
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(if m == "tooling_setup_plan" {
                    json!({"platform": "android", "plan_token": "0123456789abcdef", "notes": [], "prompts": 1,
                        "whpx": {"state": "feature_off", "reason": "the Windows Hypervisor Platform is off"},
                        "steps": [{"id": "enable_hypervisor_platform", "what": "turn it on", "command": "Enable-WindowsOptionalFeature ..."},
                                  {"id": "restart", "what": "restart", "command": "restart Windows"}]})
                } else {
                    json!({"status": "needs_restart", "stopped": "restart Windows, then repeat", "log": "/s/log.jsonl",
                        "results": [{"command": "Enable-WindowsOptionalFeature ...", "status": "done"}, {"command": "restart Windows", "status": "needs_restart"}]})
                })
            },
            &mut out,
            &mut |q| {
                asked.push(q.to_owned());
                Ok(Some(true))
            },
        )
        .expect("run");
        assert_eq!(asked, ["Run these 2 commands (one UAC prompt you approve)?"]);
        assert_eq!(calls[0], ("tooling_setup_plan".to_owned(), json!({"platform": "android", "api": "36", "tag": null})));
        assert_eq!(calls[1].1["plan_token"], "0123456789abcdef");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("hypervisor  feature_off"), "{text}");
        assert!(text.contains("stopped (needs_restart): restart Windows, then repeat"), "{text}");
    }

    /// The calls of `setup --platform android` with a yes, each checked against the method's own parameters.
    fn android_setup_calls(accept: bool, plan_token: Option<&str>) -> Vec<(String, Value)> {
        let mut calls = Vec::new();
        let args = SetupArgs {
            xcode: None,
            runtimes: Vec::new(),
            os: vec![],
            select: false,
            try_sudo: false,
            backend: None,
            xip_sha256: None,
            platform: Some("android".into()),
            api: None,
            tag: None,
            accept_android_sdk_license: accept,
            plan: false,
            plan_token: plan_token.map(str::to_owned),
            json: false,
        };
        run(
            ToolingCmd::Setup(args),
            &mut |m, p| {
                sim_api::check_known(m, &p).expect("parameters the method takes");
                calls.push((m.to_owned(), p));
                Ok(if m == "tooling_setup_plan" {
                    setup_plan_reply()
                } else {
                    json!({"status": "complete", "results": [], "log": "/s/log.jsonl"})
                })
            },
            &mut Vec::new(),
            &mut |_| Ok(Some(true)),
        )
        .expect("run");
        calls
    }

    /// Only the run takes the license's acceptance: the plan has no such parameter and refuses it.
    fn assert_only_the_run_accepts(calls: &[(String, Value)]) {
        let methods: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(methods, ["tooling_setup_plan", "tooling_setup"]);
        assert!(calls[0].1.get("accept_android_sdk_license").is_none(), "{}", calls[0].1);
        assert_eq!(calls[1].1["accept_android_sdk_license"], true);
    }

    #[test]
    fn setup_accepts_the_license_by_flag_for_the_run_alone() {
        assert_only_the_run_accepts(&android_setup_calls(true, None));
        // A run of a plan reviewed earlier is that one call.
        let run = android_setup_calls(true, Some("0123456789abcdef"));
        assert_eq!((run.len(), run[0].0.as_str()), (1, "tooling_setup"));
        assert_eq!(run[0].1["accept_android_sdk_license"], true);
    }

    const LICENSE_CHILD: &str = "SIMEE_TEST_SETUP_LICENSE_CHILD";

    /// Runs this module's `test` again in a process of its own, whose environment has the license
    /// variable as `accepted`, or not at all: the environment is the whole process's.
    fn in_a_child(test: &str, accepted: Option<&str>) {
        let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"));
        child.args(["--exact", &format!("tooling_cli::tests::{test}"), "--nocapture"]).env(LICENSE_CHILD, "1");
        match accepted {
            Some(value) => child.env("SIMEE_ACCEPT_ANDROID_SDK_LICENSE", value),
            None => child.env_remove("SIMEE_ACCEPT_ANDROID_SDK_LICENSE"),
        };
        let out = child.output().expect("run the child");
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn setup_accepts_the_license_by_variable_for_the_run_alone() {
        if std::env::var_os(LICENSE_CHILD).is_none() {
            return in_a_child("setup_accepts_the_license_by_variable_for_the_run_alone", Some("1"));
        }
        assert_only_the_run_accepts(&android_setup_calls(false, None));
    }

    /// A yes to the plan is no yes to the license.
    #[test]
    fn setup_accepts_no_license_without_the_flag_or_the_variable() {
        if std::env::var_os(LICENSE_CHILD).is_none() {
            return in_a_child("setup_accepts_no_license_without_the_flag_or_the_variable", None);
        }
        let calls = android_setup_calls(false, None);
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|(_, p)| p.get("accept_android_sdk_license").is_none()), "{calls:?}");
    }

    #[test]
    fn setup_without_a_yes_runs_nothing() {
        let mut calls = Vec::new();
        let args = SetupArgs {
            xcode: None,
            runtimes: Vec::new(),
            os: vec![],
            select: false,
            try_sudo: false,
            backend: None,
            xip_sha256: None,
            platform: None,
            api: None,
            tag: None,
            accept_android_sdk_license: false,
            plan: false,
            plan_token: None,
            json: false,
        };
        let r = run(
            ToolingCmd::Setup(args),
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(setup_plan_reply())
            },
            &mut Vec::new(),
            &mut |_| Ok(None),
        );
        assert!(r.is_err());
        assert_eq!(calls.len(), 1, "only the plan");
    }

    #[test]
    fn check_prints_each_package_and_what_it_cant_say() {
        let reply = json!({"updates": 1, "stale": true, "stale_reason": "the manifests are 50 h old", "errors": ["x isn't cached"],
            "items": [
                {"id": "platform-tools", "installed": "37.0.1", "status": "update", "channel": "stable", "channel_from": "install", "pinned": false,
                    "newest": {"revision": "37.0.3", "channel": "stable", "archive_bytes": 17_000_000}},
                {"id": "system-images;android-34;google-xr;arm64-v8a", "installed": "8", "status": "ahead", "channel": "stable", "channel_from": "setting", "pinned": true,
                    "newest": {"revision": "7", "channel": "stable", "archive_bytes": 1}},
                {"id": "system-images;android-36;default;arm64-v8a", "installed": "2", "status": "unknown", "channel": "stable", "pinned": false,
                    "reason": "no repository manifest lists it"}]});
        let args = CheckArgs { channel: Some("beta".into()), refresh: false, offline: true, platform: None, os: vec![], json: false };
        let (text, calls) = printed(ToolingCmd::Check(args), reply);
        assert_eq!(calls, [("tooling_check".to_owned(), json!({"channel": "beta", "refresh": false, "offline": true}))]);
        assert!(
            text.contains("platform-tools  37.0.1 -> 37.0.3 (stable, 17.0 MB)  update available  channel: stable (installed from)"),
            "{text}"
        );
        assert!(text.contains("channel: stable (channel setting: --channel, else stable)"), "{text}");
        assert!(
            text.contains("8  newer than 7 in stable: not downgraded  channel: stable (channel setting: --channel, else stable)  pinned"),
            "{text}"
        );
        assert!(text.contains("2  unknown: no repository manifest lists it"), "{text}");
        assert!(text.contains("1 update available") && text.contains("stale: the manifests are 50 h old"), "{text}");
        assert!(text.contains("error: x isn't cached"), "{text}");
    }

    #[test]
    fn images_list_keeps_its_columns_aligned_for_a_long_name() {
        let reply = json!({"action": "list", "images": [
            {"name": "36", "bytes": 1_000_000_000u64, "used_by": [], "package": "p1"},
            {"name": "37.0/google_apis_playstore_ps16k", "bytes": 2_000_000_000u64, "used_by": [], "package": "p2"}]});
        let (text, _) = printed(
            ToolingCmd::Images(ImagesArgs {
                action: "list".into(),
                images: vec![],
                channel: None,
                dry_run: false,
                run: false,
                yes: false,
                accept_android_sdk_license: false,
                json: false,
            }),
            reply,
        );
        let cols: Vec<usize> = text.lines().map(|l| l.find("unused").expect("column")).collect();
        assert_eq!(cols[0], cols[1], "{text}");
    }

    #[test]
    fn a_failed_item_is_an_error_after_the_output() {
        let r =
            json!({"results": [{"id": "a", "status": "installed"}, {"id": "b", "status": "failed"}, {"image": "i", "status": "failed"}]});
        assert_eq!(any_failed(&r).expect_err("failed").to_string(), "failed: b, i");
        assert!(any_failed(&json!({"results": [{"id": "a", "status": "installed"}]})).is_ok());
        let mut out = Vec::new();
        let r = change(
            "tooling_install",
            json!({}),
            true,
            true,
            &mut |_, _| Ok(json!({"results": [{"id": "b", "status": "failed"}]})),
            &mut out,
            &mut |_| panic!(),
        );
        assert!(r.is_err() && !out.is_empty(), "printed, then failed");
    }

    #[test]
    fn check_does_not_call_a_stale_row_up_to_date() {
        let item =
            json!({"id": "platform-tools", "installed": "37", "status": "up_to_date", "channel": "stable", "channel_from": "setting"});
        let args = || CheckArgs { channel: None, refresh: false, offline: true, platform: None, os: vec![], json: false };
        let (fresh, _) = printed(ToolingCmd::Check(args()), json!({"updates": 0, "stale": false, "items": [item.clone()]}));
        let (old, _) = printed(ToolingCmd::Check(args()), json!({"updates": 0, "stale": true, "items": [item]}));
        assert!(fresh.contains("37  up to date (stable)"), "{fresh}");
        assert!(old.contains("up to date as of the old manifests"), "{old}");
        assert!(!old.contains("set by --channel"), "{old}");
    }

    fn policy_args() -> PolicyArgs {
        PolicyArgs { download: None, apply: None, delete: None, window: None, lock: None, snapshot_lock: false, yes: false, json: false }
    }

    fn try_policy(a: PolicyArgs, answer: Option<bool>) -> (Result<()>, Vec<String>, Vec<String>) {
        let (mut asked, mut calls, mut out) = (Vec::new(), Vec::new(), Vec::new());
        let r = run(
            ToolingCmd::Policy(a),
            &mut |m, p| {
                calls.push(format!("{m} {p}"));
                Ok(json!({"policy": {"download": "auto", "apply": "ask", "delete": "never", "window": null},
                    "effective": {"download": "ask", "apply": "ask", "delete": "never"},
                    "lock": {"path": "/s/tooling/simee-tooling.lock", "exists": false, "packages": null}, "pins": []}))
            },
            &mut out,
            &mut |q| {
                asked.push(q.to_owned());
                Ok(answer)
            },
        );
        (r, asked, calls)
    }

    #[test]
    fn policy_asks_before_setting_auto_and_not_before_tightening() {
        let a = PolicyArgs { download: Some("auto".into()), delete: Some("never".into()), ..policy_args() };
        let (r, asked, calls) = try_policy(a, Some(true));
        r.expect("agreed");
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("Loosen"), "{asked:?}");
        assert_eq!(calls.len(), 1);
        assert!(calls[0].starts_with("tooling_policy ") && calls[0].contains(r#""download":"auto""#), "{calls:?}");

        let (r, asked, calls) = try_policy(PolicyArgs { download: Some("auto".into()), ..policy_args() }, Some(false));
        assert!(r.expect_err("declined").to_string().contains("not changed"));
        assert_eq!((asked.len(), calls.len()), (1, 0), "a no changes nothing");

        let (r, _, calls) = try_policy(PolicyArgs { download: Some("auto".into()), ..policy_args() }, None);
        assert!(r.expect_err("no terminal").to_string().contains("--yes"));
        assert!(calls.is_empty(), "a script without --yes sets nothing");

        let (r, asked, calls) = try_policy(PolicyArgs { download: Some("auto".into()), yes: true, ..policy_args() }, None);
        r.expect("--yes");
        assert_eq!((asked.len(), calls.len()), (0, 1));

        // Everything else that may loosen asks too: `ask` over a `never`, a window, a lock, a snapshot.
        for a in [
            PolicyArgs { delete: Some("ask".into()), ..policy_args() },
            PolicyArgs { window: Some("00:00-23:59".into()), ..policy_args() },
            PolicyArgs { lock: Some("/farm.lock".into()), ..policy_args() },
            PolicyArgs { snapshot_lock: true, ..policy_args() },
        ] {
            let (r, asked, calls) = try_policy(a, None);
            assert!(r.is_err() && asked.len() == 1 && calls.is_empty(), "loosens without a person's yes");
        }
        let (r, asked, calls) = try_policy(PolicyArgs { apply: Some("never".into()), window: Some("none".into()), ..policy_args() }, None);
        r.expect("tightening");
        assert_eq!((asked.len(), calls.len()), (0, 1));
        let (r, asked, calls) = try_policy(policy_args(), None);
        r.expect("read");
        assert_eq!((asked.len(), calls.len()), (0, 1));
    }

    #[test]
    fn cache_write_is_sent_for_ios_only_and_only_when_given() {
        let stage = |platform: &str, cache_write: bool| {
            let mut sent = Vec::new();
            let args = StageArgs {
                items: vec!["ios:24B8118".into()],
                channel: None,
                platform: platform.into(),
                os: vec![],
                yes: true,
                accept_android_sdk_license: false,
                source: None,
                cache: None,
                cache_write,
                json: false,
            };
            let ran = run(
                ToolingCmd::Stage(args),
                &mut |m, p| {
                    sent.push((m.to_owned(), p));
                    Ok(json!({"results": []}))
                },
                &mut Vec::new(),
                &mut |_| Ok(None),
            );
            ran.map(|()| sent.remove(0))
        };
        let (method, params) = stage("ios", true).expect("sent");
        assert!(params["cache_write"] == true && fills_a_cache(&method, &params), "{params}");
        let (method, params) = stage("ios", false).expect("sent");
        assert!(params.get("cache_write").is_none() && !fills_a_cache(&method, &params), "{params}");
        assert!(
            fills_a_cache("tooling_stage", &json!({"source": "installed"})) && !fills_a_cache("tooling_stage", &json!({"source": "auto"}))
        );
        let dir = json!({"platform": "ios", "cache": "/srv/runtimes"});
        assert!(fills_a_cache("tooling_stage", &dir) && !fills_a_cache("tooling_apply", &dir), "a directory is filled unasked");
        assert!(stage("android", true).expect_err("android").to_string().contains("--platform ios"));
    }

    #[test]
    fn a_relative_cache_is_made_absolute_here_and_a_url_is_left_alone() {
        let c = absolute_cache("rtcache").expect("path");
        assert!(std::path::Path::new(&c).is_absolute() && c.ends_with("rtcache"), "{c}");
        assert_eq!(absolute_cache("https://m.example/rt?t=1").expect("url"), "https://m.example/rt?t=1");
        assert_eq!(absolute_cache("s3://farm-cache/rt").expect("bucket"), "s3://farm-cache/rt");
    }

    #[test]
    fn a_stage_prints_what_served_a_runtime_and_what_did_not() {
        let r = json!({"results": [
            {"id": "ios:24B8118", "status": "staged", "revision": "24B8118", "bytes": 8_000_000_000u64, "source": "catalog",
             "native_skipped": ["cache: ios-24B8118 wasn't read from s3://farm-cache/rt: no AWS credentials"]},
            {"id": "tvos:24K122", "status": "staged", "revision": "24K122", "bytes": 4_000_000_000u64, "source": "cache",
             "object": "s3://farm-cache/rt/tvos-24K122/a.dmg"},
            {"id": "ios:23F81a", "status": "installed", "revision": "23F81a", "source": "xcodebuild",
             "cache_fill": {"stored": false, "reason": "no image"}},
            {"id": "watchos:23T570", "status": "staged", "bytes": 1, "cache_fill": {"stored": true, "object": "s3://farm-cache/rt/w.dmg", "was_there": false}},
            {"id": "xros:23N1", "status": "staged", "bytes": 1, "cache_fill": {"stored": true, "object": "s3://farm-cache/rt/x.dmg", "was_there": true}},
            {"id": "ios:23E244", "status": "stored", "revision": "23E244", "source": "installed",
             "cache_fill": {"stored": true, "dir": "/srv/rt/ios-23E244", "was_there": false, "from": "installed image"}},
            {"id": "ios:23C54", "status": "failed", "revision": "23C54", "source": "installed", "reason": "two .dmg files",
             "cache_fill": {"stored": false, "reason": "two .dmg files"}},
            {"id": "ios:22G86", "status": "failed", "revision": "22G86", "source": "cache", "reason": "cache: no entry"}]});
        let mut out = Vec::new();
        print_change(&r, &mut out).expect("printed");
        let text = String::from_utf8(out).expect("text");
        for line in [
            "source: catalog\n",
            "not used: cache: ios-24B8118 wasn't read from s3://farm-cache/rt: no AWS credentials\n",
            "source: cache, s3://farm-cache/rt/tvos-24K122/a.dmg\n",
            "source: xcodebuild\n",
            "cache: no entry\n",
            "not stored in the cache: no image\n",
            "in the cache: s3://farm-cache/rt/w.dmg\n",
            "in the cache already: s3://farm-cache/rt/x.dmg\n",
            "stored              ios:23E244  r23E244, nothing downloaded\n",
            "in the cache: /srv/rt/ios-23E244 (from the installed image)\n",
        ] {
            assert!(text.contains(line), "{line}: {text}");
        }
        assert_eq!(text.matches("source: ").count(), 3, "nothing served the failed one: {text}");
        assert_eq!(text.matches("two .dmg files").count(), 1, "a reason is said once: {text}");
    }

    #[test]
    fn a_relative_lock_path_is_made_absolute_here() {
        let (r, _, calls) = try_policy(PolicyArgs { lock: Some("farm.lock".into()), yes: true, ..policy_args() }, None);
        r.expect("run");
        let sent: Value = serde_json::from_str(calls[0].trim_start_matches("tooling_policy ")).expect("params");
        let lock = sent["lock"].as_str().expect("lock");
        assert!(std::path::Path::new(lock).is_absolute() && lock.ends_with("farm.lock"), "{lock}");
    }

    #[test]
    fn unpinning_asks_and_pinning_does_not() {
        let reply = json!({"item": "platform-tools", "pinned": false, "changed": true, "pins": []});
        let pin = |unpin, yes, answer| {
            let (mut out, mut asked) = (Vec::new(), 0);
            let r = run(
                ToolingCmd::Pin(PinArgs { item: Some("platform-tools".into()), unpin, yes, json: false }),
                &mut |_, _| Ok(reply.clone()),
                &mut out,
                &mut |_| {
                    asked += 1;
                    Ok(answer)
                },
            );
            (r.is_ok(), asked)
        };
        assert_eq!(pin(true, false, None), (false, 1), "no terminal, no --yes");
        assert_eq!(pin(true, false, Some(false)), (false, 1));
        assert_eq!(pin(true, false, Some(true)), (true, 1));
        assert_eq!(pin(true, true, None), (true, 0));
        assert_eq!(pin(false, false, None), (true, 0), "a pin only tightens");
    }

    #[test]
    fn policy_prints_what_each_class_does_now() {
        let (mut out, mut ask) = (Vec::new(), |_: &str| Ok(None));
        let r = json!({"policy": {"download": "auto", "apply": "ask", "delete": "never", "window": "02:00-04:00"},
            "effective": {"download": "ask", "apply": "ask", "delete": "never"},
            "lock": {"path": "/s/l.lock", "exists": true, "packages": 2, "drift": [
                {"id": "platform-tools", "locked": "37.0.3", "installed": null, "kind": "missing"},
                {"id": "system-images;android-36;google_apis;arm64-v8a", "locked": "6", "installed": "7", "kind": "different"}]},
            "pins": ["platform-tools"], "note": "auto needs a lock"});
        run(ToolingCmd::Policy(policy_args()), &mut |_, _| Ok(r.clone()), &mut out, &mut ask).expect("run");
        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "download auto (asks: no usable lock file)\n\
             apply    ask\n\
             delete   never\n\
             window   02:00-04:00\n\
             lock     /s/l.lock (2 packages)\n\
             drift    platform-tools  locked 37.0.3  not installed\n\
             drift    system-images;android-36;google_apis;arm64-v8a  locked 6  installed 7\n\
             pinned   platform-tools\n\
             note: auto needs a lock\n"
        );
    }

    #[test]
    fn pin_names_what_changed() {
        let reply = json!({"item": "platform-tools", "pinned": true, "changed": true, "pins": ["platform-tools"]});
        let (out, calls) =
            printed(ToolingCmd::Pin(PinArgs { item: Some("platform-tools".into()), unpin: false, yes: false, json: false }), reply);
        assert_eq!(out, "pinned platform-tools\npinned   platform-tools\n");
        assert_eq!(calls, [("tooling_pin".to_owned(), json!({"item": "platform-tools", "unpin": false}))]);
        let (out, _) = printed(ToolingCmd::Pin(PinArgs { item: None, unpin: false, yes: false, json: false }), json!({"pins": []}));
        assert_eq!(out, "no pins\n");
    }

    #[test]
    fn xcode_prints_the_pin_what_is_in_use_and_what_is_installed() {
        let reply = json!({
            "pin": {"dir": "/A/Xcode-26.6.app/Contents/Developer", "exists": true, "simulator_kit": true, "version": "26.6.0"},
            "in_use": {"dir": "/A/Xcode-26.6.app/Contents/Developer", "source": "simee pin", "reason": "simee pin names it"},
            "installed": [{"dir": "/A/Xcode-26.6.app/Contents/Developer", "version": "26.6.0", "simulator_kit": true}],
            "changed": true,
        });
        let cmd = ToolingCmd::Xcode(XcodeArgs { action: None, path: Some("/A/Xcode-26.6.app".into()), unpin: false, json: false });
        let (out, calls) = printed(cmd, reply);
        assert_eq!(
            out,
            "pinned\npin     /A/Xcode-26.6.app/Contents/Developer\nin use  /A/Xcode-26.6.app/Contents/Developer (simee pin)\n\
             why     simee pin names it\n        26.6.0   /A/Xcode-26.6.app/Contents/Developer\n"
        );
        assert_eq!(calls, [("tooling_xcode".to_owned(), json!({"developer_dir": "/A/Xcode-26.6.app", "unpin": false}))]);
        let reply = json!({"pin": null, "in_use": {"error": "no Xcode"}, "installed": [], "changed": false});
        let (out, _) = printed(ToolingCmd::Xcode(XcodeArgs { action: None, path: None, unpin: true, json: false }), reply);
        assert_eq!(out, "already unpinned; nothing changed\npin     none\nin use  none: no Xcode\n");
    }

    #[test]
    fn sdk_prints_the_setting_the_sdk_in_use_and_what_changed() {
        let reply = json!({"setting": {"path": "/sdk", "exists": true}, "sdk_root": "/sdk", "source": "simee's SDK location setting",
            "warnings": [], "state_file": "/s/android-sdk.json", "changed": true});
        let cmd = ToolingCmd::Sdk(SdkArgs { path: Some("/sdk".into()), clear: false, json: false });
        let (out, calls) = printed(cmd, reply);
        assert_eq!(out, "saved\nsetting /sdk\nin use  /sdk (simee's SDK location setting)\n");
        assert_eq!(calls, [("tooling_sdk".to_owned(), json!({"path": "/sdk", "clear": false}))]);
        let reply = json!({"setting": null, "sdk_root": null, "source": "the standard location", "warnings": ["w"], "changed": false});
        let (out, _) = printed(ToolingCmd::Sdk(SdkArgs { path: None, clear: true, json: false }), reply);
        assert_eq!(out, "already cleared; nothing changed\nsetting none\nin use  none\nwarning: w\n");
    }

    fn images_cmd(action: &str, names: &[&str], yes: bool, run: bool) -> ToolingCmd {
        ToolingCmd::Images(ImagesArgs {
            action: action.into(),
            images: names.iter().map(|n| (*n).to_owned()).collect(),
            channel: None,
            dry_run: false,
            run,
            yes,
            accept_android_sdk_license: false,
            json: false,
        })
    }

    #[test]
    fn images_list_prints_each_image_and_what_the_project_asks_for() {
        let reply = json!({"action": "list", "images": [
            {"name": "36", "package": "system-images;android-36;google_apis;arm64-v8a", "bytes": 4_000_000_000u64, "used_by": ["avd pixel"]},
            {"name": "35/aosp", "package": "p2", "bytes": 3_000_000_000u64, "used_by": []}],
            "project": {"file": "/p/simee.toml", "images": [{"name": "36", "installed": true}, {"name": "34", "installed": false}]}});
        let (out, calls) = printed(images_cmd("list", &[], false, false), reply);
        assert!(out.contains("36") && out.contains("used by avd pixel") && out.contains("35/aosp") && out.contains("unused"), "{out}");
        assert!(out.contains("project /p/simee.toml:") && out.contains("missing"), "{out}");
        assert_eq!(calls[0].0, "tooling_images");
        assert_eq!(calls[0].1["action"], "list");
    }

    #[test]
    fn images_remove_plans_and_deletes_only_with_run_after_a_yes() {
        let plan = json!({"action": "remove", "dry_run": true, "plan_token": "abc", "results": [
            {"image": "35", "status": "would_remove", "reason": "unused"},
            {"image": "36", "status": "refused", "reason": "referenced by avd pixel"}]});
        let (out, calls) = printed(images_cmd("remove", &["35", "36"], false, false), plan.clone());
        assert!(out.contains("36: refused (referenced by avd pixel)") && out.contains("repeat with --run"), "{out}");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1["dry_run"], true);

        let mut calls = Vec::new();
        let mut asked = Vec::new();
        let mut out = Vec::new();
        run(
            images_cmd("remove", &["35", "36"], false, true),
            &mut |m, p| {
                calls.push((m.to_owned(), p.clone()));
                Ok(if p["dry_run"] == true {
                    plan.clone()
                } else {
                    json!({"action": "remove", "results": [{"image": "35", "status": "deleted"}]})
                })
            },
            &mut out,
            &mut |q| {
                asked.push(q.to_owned());
                Ok(Some(true))
            },
        )
        .expect("run");
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("35"), "{asked:?}");
        assert_eq!(calls[1].1["dry_run"], false);
        assert_eq!(calls[1].1["plan_token"], "abc");
        assert!(String::from_utf8(out).expect("utf8").contains("35: deleted"));
    }

    #[test]
    fn images_install_asks_once_for_the_policy_and_repeats_for_what_waited() {
        let mut calls = Vec::new();
        let mut out = Vec::new();
        run(
            images_cmd("install", &["36", "34"], false, false),
            &mut |m, p| {
                calls.push((m.to_owned(), p.clone()));
                Ok(if p["confirm"] == true {
                    json!({"action": "install", "results": [{"image": "36", "status": "installed"}]})
                } else {
                    json!({"action": "install", "results": [
                        {"image": "36", "status": "needs_confirmation", "would": "download 2 GB", "reason": "policy asks"},
                        {"image": "34", "status": "have"}]})
                })
            },
            &mut out,
            &mut |_| Ok(Some(true)),
        )
        .expect("run");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].1["images"], json!(["36"]));
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("34: have") && text.contains("36: installed"), "{text}");
    }

    #[test]
    fn list_prints_a_line_an_item_then_homes_and_total() {
        let reply = json!({
            "sdk_root": "/sdk",
            "avd_homes": [{"path": "/home/.android/avd", "sources": ["env"], "exists": true}, {"path": "/lane", "sources": ["registry"], "exists": false}],
            "items": [
                {"kind": "system_image", "id": "system-images;android-36;google_apis;arm64-v8a", "revision": "6", "bytes": 4_300_000_000u64,
                 "in_use": true, "in_use_by": ["emulator-5554"], "referenced_by": [{"kind": "avd", "id": "pixel"}, {"kind": "golden", "id": "g"}]},
                {"kind": "system_image", "id": "system-images;android-35;default;arm64-v8a", "revision": "2", "bytes": 2_000_000,
                 "in_use": false, "in_use_by": [], "referenced_by": []},
                {"kind": "system_image", "id": "system-images;android-34;default;arm64-v8a", "bytes": 1_000_000, "in_use": null, "in_use_by": [], "referenced_by": []},
                {"kind": "golden", "id": "g", "bytes": 3_000_000, "in_use": false, "in_use_by": [], "referenced_by": []},
                {"kind": "sdk_emulator", "id": "emulator", "revision": "37.2.13", "in_use": false, "in_use_by": [], "referenced_by": [], "loaded": true},
                {"kind": "platform_tools", "id": "platform-tools", "revision": "37.0.3", "bytes": 512, "in_use": null, "in_use_by": [], "referenced_by": []},
                {"kind": "ffmpeg", "id": "ffmpeg", "path": "/usr/bin/ffmpeg", "revision": "7.1.1", "found": true, "usable": true, "in_use": null, "in_use_by": [], "referenced_by": []},
                {"kind": "ffmpeg", "id": "ffmpeg", "path": "", "found": false, "usable": false, "in_use": null, "in_use_by": [], "referenced_by": []},
                {"kind": "orphan_avd_dir", "id": "gone.avd", "bytes": 4096, "in_use": false, "in_use_by": [], "referenced_by": [], "empty": true}
            ],
            "bytes": 4_302_004_608u64
        });
        let (out, calls) = printed(
            ToolingCmd::List(ListArgs { kind: None, platform: None, os: vec![], no_sizes: false, json: false, missing: false }),
            reply,
        );
        assert_eq!(calls, [("tooling_inventory".to_owned(), json!({"kind": null, "sizes": true}))]);
        assert_eq!(
            out,
            "system_image  system-images;android-36;google_apis;arm64-v8a  rev 6  4.3 GB  in use (emulator-5554)  2 refs\n\
             system_image  system-images;android-35;default;arm64-v8a  rev 2  2.0 MB  idle  unreferenced\n\
             system_image  system-images;android-34;default;arm64-v8a  1.0 MB  use unknown  unreferenced\n\
             golden  g  3.0 MB  idle  unreferenced\n\
             sdk_emulator  emulator  rev 37.2.13  idle  loaded  not managed\n\
             platform_tools  platform-tools  rev 37.0.3  512 B  use unknown\n\
             ffmpeg  usable  rev 7.1.1  /usr/bin/ffmpeg\n\
             ffmpeg  missing (recordings stay H.264)\n\
             orphan_avd_dir  gone.avd  4.1 kB  idle  empty\n\
             AVD home /home/.android/avd\n\
             1 AVD home recorded earlier is gone (`simee tooling list --missing` lists them)\n\
             SDK /sdk\n\
             total on disk: 4.3 GB, of which unreferenced 2.0 MB (idle images and orphan AVD directories; goldens and images of unknown use aren't counted)\n"
        );
    }

    #[test]
    fn missing_lists_gone_homes_and_the_stock_note_comes_first() {
        let reply = json!({
            "avd_homes": [{"path": "/a", "exists": false}, {"path": "/b", "exists": false}],
            "items": [{"kind": "platform_tools", "id": "platform-tools", "in_use": null, "referenced_by": []}],
            "stock_emulators_running": true,
            "unidentified_emulators_running": true
        });
        let (out, _) = printed(
            ToolingCmd::List(ListArgs { kind: None, platform: None, os: vec![], no_sizes: true, json: false, missing: false }),
            reply.clone(),
        );
        assert!(out.starts_with("a stock emulator is running"), "{out}");
        assert!(out.contains("2 AVD homes recorded earlier are gone"), "{out}");
        assert!(!out.contains("(missing)"), "{out}");
        let (out, _) = printed(
            ToolingCmd::List(ListArgs { kind: None, platform: None, os: vec![], no_sizes: true, json: false, missing: true }),
            reply,
        );
        assert!(out.contains("AVD home /a (missing)\nAVD home /b (missing)\n"), "{out}");
        assert!(!out.contains("recorded earlier"), "{out}");
    }

    #[test]
    fn an_advertised_stock_emulator_prints_no_use_unknown_warning() {
        let reply = json!({
            "avd_homes": [],
            "items": [{"kind": "platform_tools", "id": "platform-tools", "in_use": false, "referenced_by": []}],
            "stock_emulators_running": true,
            "unidentified_emulators_running": false
        });
        let (out, _) = printed(
            ToolingCmd::List(ListArgs { kind: None, platform: None, os: vec![], no_sizes: true, json: false, missing: false }),
            reply,
        );
        assert!(!out.contains("a stock emulator is running"), "{out}");
    }

    #[test]
    fn list_passes_kind_and_no_sizes_and_prints_json() {
        let reply = json!({"items": [], "avd_homes": []});
        let (out, calls) = printed(
            ToolingCmd::List(ListArgs {
                kind: Some("golden".into()),
                platform: None,
                os: vec![],
                no_sizes: true,
                json: true,
                missing: false,
            }),
            reply.clone(),
        );
        assert_eq!(calls[0].1, json!({"kind": "golden", "sizes": false}));
        assert_eq!(serde_json::from_str::<Value>(&out).expect("json"), reply);
    }

    #[test]
    fn list_prints_the_apple_half_and_its_mismatches() {
        let mismatch = json!({"xcode": "Xcode 27.2.0 (27B52)", "sdk": "appletvos27.2", "status": "missing",
            "reason": "the tvOS 27.2 SDK (24K122) is paired with runtime 24K122, which isn't installed",
            "fix": "xcrun simctl runtime match set appletvos27.2 24K150"});
        let reply = json!({"platform": "ios", "items": [
                {"kind": "sim_runtime", "id": "com.apple.CoreSimulator.SimRuntime.tvOS-27-2", "revision": "24K150", "bytes": 3_753_865_700_u64,
                 "in_use": false, "in_use_by": [], "referenced_by": [{"kind": "sim_device", "id": "A"}], "devices": 2}],
            "device_sets": [{"path": "/d", "exists": true, "devices": 2}, {"path": "/gone", "exists": false}],
            "mismatches": [mismatch], "bytes": 3_753_865_700_u64});
        let (out, calls) = printed(
            ToolingCmd::List(ListArgs {
                kind: None,
                platform: Some("ios".into()),
                os: vec![],
                no_sizes: false,
                json: false,
                missing: false,
            }),
            reply,
        );
        assert_eq!(calls[0].1, json!({"kind": null, "sizes": true, "platform": "ios"}));
        assert!(
            out.contains("sim_runtime  com.apple.CoreSimulator.SimRuntime.tvOS-27-2  rev 24K150  3.8 GB  idle  1 refs  2 devices\n"),
            "{out}"
        );
        assert!(out.contains("device set /d (2 devices)\ndevice set /gone (missing)\n"), "{out}");
        assert!(
            out.contains("appletvos27.2  missing: the tvOS 27.2 SDK") && out.contains("  fix: xcrun simctl runtime match set"),
            "{out}"
        );

        let check = json!({"items": [], "updates": 0, "apple": {"platform": "ios", "updates": 1, "mismatches": 1, "matches": [
            {"xcode": "X", "sdk": "watchos27.2", "status": "match"}, {"xcode": "X", "sdk": "appletvos27.2", "status": "missing", "reason": "r"}],
            "items": [{"kind": "xcode", "id": "Xcode 26.4.0 (17E192)", "installed": "26.4.0", "status": "update", "newest": {"version": "27.2.0"}}]}});
        let args = CheckArgs { channel: None, refresh: false, offline: false, platform: None, os: vec![], json: false };
        let (out, _) = printed(ToolingCmd::Check(args), check);
        assert!(out.contains("Xcode 26.4.0 (17E192)  26.4.0 -> 27.2.0  update available\n"), "{out}");
        assert!(out.contains("X appletvos27.2  missing: r\n") && !out.contains("watchos27.2"), "{out}");
        assert!(out.contains("apple: 1 update available, 1 SDK paired with a missing runtime"), "{out}");
    }

    #[test]
    fn list_prints_the_registry_note_and_the_stock_emulator_warning() {
        let reply = json!({"items": [], "avd_homes": [], "registry_note": "r.json doesn't parse", "stock_emulators_running": true, "unidentified_emulators_running": true});
        let (out, _) = printed(
            ToolingCmd::List(ListArgs { kind: None, platform: None, os: vec![], no_sizes: true, json: false, missing: false }),
            reply,
        );
        assert!(out.contains("registry: r.json doesn't parse\n"), "{out}");
        assert!(out.contains("a stock emulator is running"), "{out}");
    }

    /// What a call returns, as the server shapes it.
    fn ask_reply() -> Value {
        json!({"method": "tooling_stage", "needs_confirmation": true, "results": [
            {"id": "platform-tools", "status": "needs_confirmation", "would": "download 17.0 MB", "reason": "the policy asks a person first"}]})
    }

    #[test]
    fn a_stage_that_needs_a_yes_asks_then_repeats_with_confirm_for_just_those_items() {
        let staged = json!({"needs_confirmation": false, "results": [
            {"id": "platform-tools", "status": "staged", "revision": "37.0.3", "bytes": 17_000_000, "next": "`tooling_apply` switches it in"}]});
        let mut calls = Vec::new();
        let mut out = Vec::new();
        let mut asked = Vec::new();
        run(
            ToolingCmd::Stage(StageArgs {
                items: vec![],
                channel: None,
                platform: "android".into(),
                os: vec![],
                yes: false,
                accept_android_sdk_license: false,
                source: None,
                cache: None,
                cache_write: false,
                json: false,
            }),
            &mut |m, p| {
                calls.push((m.to_owned(), p.clone()));
                Ok(if p["confirm"] == true { staged.clone() } else { ask_reply() })
            },
            &mut out,
            &mut |q| {
                asked.push(q.to_owned());
                Ok(Some(true))
            },
        )
        .expect("run");
        assert_eq!(calls.len(), 2);
        assert_eq!(
            (calls[0].1["confirm"].clone(), calls[1].1["confirm"].clone(), calls[1].1["items"].clone()),
            (json!(false), json!(true), json!(["platform-tools"]))
        );
        assert!(asked[0].contains("platform-tools: download 17.0 MB") && asked[0].contains("Go ahead?"), "{asked:?}");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("staged") && text.contains("r37.0.3 staged (17.0 MB)"), "{text}");
    }

    #[test]
    fn a_no_changes_nothing_and_yes_never_asks() {
        let mut calls = 0;
        let mut out = Vec::new();
        let e = run(
            ToolingCmd::Stage(StageArgs {
                items: vec![],
                channel: None,
                platform: "android".into(),
                os: vec![],
                yes: false,
                accept_android_sdk_license: false,
                source: None,
                cache: None,
                cache_write: false,
                json: false,
            }),
            &mut |_, _| {
                calls += 1;
                Ok(ask_reply())
            },
            &mut out,
            &mut |_| Ok(Some(false)),
        )
        .expect_err("declined");
        assert_eq!((e.to_string(), calls), ("not changed".to_owned(), 1));
        let mut out = Vec::new();
        run(
            ToolingCmd::Apply(ApplyArgs { items: vec!["platform-tools".into()], when: Some("idle".into()), wait_secs: Some(60), platform: "android".into(), no_prewarm: false, yes: true, json: false }),
            &mut |m, p| {
                assert_eq!(m, "tooling_apply");
                assert_eq!((p["confirm"].clone(), p["when"].clone(), p["wait_secs"].clone()), (json!(true), json!("idle"), json!(60)));
                Ok(json!({"results": [{"id": "platform-tools", "status": "busy", "reason": "in use by emulator-5554", "in_use_by": ["emulator-5554"],
                    "hint": "stop those devices"}]}))
            },
            &mut out,
            &mut |_| panic!("--yes asks nothing"),
        )
        .expect("run");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("busy") && text.contains("in use by emulator-5554") && text.contains("stop those devices"), "{text}");
    }

    #[test]
    fn a_rollback_names_the_item_and_prints_both_revisions() {
        let reply = json!({"results": [{"id": "platform-tools", "status": "rolled_back", "from": "37.0.3", "to": "36"}]});
        let (out, calls) = printed(
            ToolingCmd::Rollback(RollbackArgs { item: "platform-tools".into(), when: None, wait_secs: None, yes: true, json: false }),
            reply,
        );
        assert_eq!(calls[0].0, "tooling_rollback");
        assert_eq!(calls[0].1["item"], "platform-tools");
        assert!(out.contains("rolled_back") && out.contains("37.0.3 -> 36"), "{out}");
    }
    fn clean_args() -> CleanArgs {
        CleanArgs {
            platform: None,
            compact: false,
            older_than_days: None,
            include_devices: false,
            plan_token: None,
            only: vec![],
            devices: vec![],
            all_devices: false,
            yes: false,
            yes_all_devices: false,
            json: false,
        }
    }

    fn plan_reply() -> Value {
        json!({"plan_token": "0123456789abcdef", "reclaimable_bytes": 2_000_000, "compactable_bytes": 0, "device_bytes": 5_000_000,
            "candidates": [
                {"step": "delete", "kind": "system_image", "id": "system-images;android-35;default;arm64-v8a", "bytes": 2_000_000, "device": false,
                 "reason": "no AVD or golden in the 1 scanned homes uses it"},
                {"step": "delete", "kind": "avd", "id": "tv", "bytes": 5_000_000, "device": true, "reason": "a device, deleted only by name"}],
            "kept": [{"kind": "system_image", "id": "system-images;android-36;google_apis;arm64-v8a", "why": "referenced by avd pixel"}]})
    }

    #[test]
    fn clean_without_a_token_only_plans_and_prints_the_token() {
        let (out, calls) = printed(ToolingCmd::Clean(clean_args()), plan_reply());
        assert_eq!(calls, [("tooling_cleanup".to_owned(), json!({"compact": false, "older_than_days": null, "include_devices": false}))]);
        assert!(out.contains("delete  system_image  system-images;android-35;default;arm64-v8a  2.0 MB"), "{out}");
        assert!(out.contains("[device: by name only]"), "{out}");
        assert!(out.contains("kept    system_image  system-images;android-36;google_apis;arm64-v8a  referenced by avd pixel"), "{out}");
        assert!(out.contains("would free 2.0 MB"), "{out}");
        assert!(out.contains("plan token: 0123456789abcdef  (simee tooling clean --plan-token 0123456789abcdef"), "{out}");
    }

    #[test]
    fn clean_for_ios_names_the_platform_and_prints_what_it_clears() {
        let reply = json!({"plan_token": "0123456789abcdef", "reclaimable_bytes": 3_000_000, "candidates": [
            {"step": "clear", "kind": "sim_cache", "id": "U1", "bytes": 1_000_000, "device": false, "reason": "caches"},
            {"step": "delete", "kind": "sim_runtime", "id": "rt", "bytes": 2_000_000, "device": false, "reason": "unused"}], "kept": []});
        let args = CleanArgs { platform: Some("ios".into()), ..clean_args() };
        let (out, calls) = printed(ToolingCmd::Clean(args), reply);
        assert_eq!(calls[0].1["platform"], "ios");
        assert!(out.contains("clear   sim_cache  U1  1.0 MB") && out.contains("delete  sim_runtime  rt  2.0 MB"), "{out}");
    }

    #[test]
    fn clean_with_a_token_asks_then_runs_with_confirm() {
        let done = json!({"results": [{"id": "x", "kind": "system_image", "status": "deleted", "freed_bytes": 2_000_000}], "freed_bytes": 2_000_000});
        let pending = json!({"results": [{"id": "x", "kind": "system_image", "status": "needs_confirmation", "would": "delete it"}]});
        let (mut calls, mut out, mut asked) = (Vec::new(), Vec::new(), Vec::new());
        let mut args = clean_args();
        args.plan_token = Some("0123456789abcdef".into());
        run(
            ToolingCmd::Clean(args),
            &mut |m, p| {
                calls.push((m.to_owned(), p.clone()));
                Ok(if p["confirm"] == true { done.clone() } else { pending.clone() })
            },
            &mut out,
            &mut |q| {
                asked.push(q.to_owned());
                Ok(Some(true))
            },
        )
        .expect("run");
        assert_eq!(calls.len(), 2);
        assert_eq!((calls[0].1["dry_run"].clone(), calls[0].1["plan_token"].clone()), (json!(false), json!("0123456789abcdef")));
        assert_eq!((calls[0].1["confirm"].clone(), calls[1].1["confirm"].clone()), (json!(false), json!(true)));
        assert!(asked[0].contains("system_image x: delete it"), "{asked:?}");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("deleted") && text.contains("freed 2.0 MB"), "{text}");
    }

    #[test]
    fn deleting_every_device_is_its_own_question_and_yes_does_not_answer_it() {
        let mut args = clean_args();
        args.plan_token = Some("t".into());
        args.all_devices = true;
        args.yes = true;
        let mut asked = Vec::new();
        let mut sent = Vec::new();
        let mut out = Vec::new();
        run(
            ToolingCmd::Clean(args),
            &mut |_, p| {
                sent.push(p);
                Ok(json!({"results": [], "freed_bytes": 0}))
            },
            &mut out,
            &mut |q| {
                asked.push(q.to_owned());
                Ok(Some(true))
            },
        )
        .expect("run");
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert!(asked[0].contains("EVERY device"), "{asked:?}");
        assert_eq!(
            (sent[0]["include_devices"].clone(), sent[0]["all_devices"].clone(), sent[0]["confirm_all_devices"].clone()),
            (json!(true), json!(true), json!(true))
        );
    }

    #[test]
    fn a_device_by_name_needs_no_bulk_question_and_a_replanned_run_shows_the_new_plan() {
        let mut args = clean_args();
        args.plan_token = Some("old".into());
        args.devices = vec!["tv".into()];
        args.yes = true;
        let mut replanned = plan_reply();
        replanned["status"] = json!("replanned");
        replanned["note"] = json!("what a cleanup would remove changed");
        let (out, calls) = printed(ToolingCmd::Clean(args), replanned);
        assert_eq!((calls[0].1["devices"].clone(), calls[0].1["confirm_all_devices"].clone()), (json!(["tv"]), json!(false)));
        assert!(out.starts_with("what a cleanup would remove changed\n"), "{out}");
        assert!(out.contains("plan token: 0123456789abcdef"), "{out}");
    }

    /// The `os` the one call was given.
    fn seen_os(calls: &std::result::Result<Vec<(String, Value)>, String>) -> Value {
        let [(_, p)] = calls.as_deref().expect("one call") else { panic!("one call: {calls:?}") };
        p["os"].clone()
    }

    #[test]
    fn an_answer_says_what_it_was_limited_to() {
        let args = || ListArgs { kind: None, platform: Some("ios".into()), os: vec![], no_sizes: true, json: false, missing: false };
        let reply =
            json!({"platform": "ios", "items": [], "mismatches": [], "scoped_to": ["ios", "tvos"], "scoped_by": "SIMEE_APPLE_OSES"});
        let (out, _) = printed(ToolingCmd::List(args()), reply);
        assert!(out.starts_with("only ios, tvos (SIMEE_APPLE_OSES)\n"), "{out}");
        let (out, _) = printed(ToolingCmd::List(args()), json!({"platform": "ios", "items": [], "mismatches": []}));
        assert!(!out.contains("only "), "{out}");
    }

    #[test]
    fn platform_ios_and_no_prewarm_reach_the_methods_and_android_sends_neither() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            c: ToolingCmd,
        }
        let run_args = |args: &[&str]| {
            let cli = Cli::try_parse_from(std::iter::once("t").chain(args.iter().copied()));
            let Ok(cli) = cli else { return Err(cli.err().map(|e| e.to_string()).unwrap_or_default()) };
            let mut seen = Vec::new();
            let r = run(
                cli.c,
                &mut |m, p| {
                    seen.push((m.to_owned(), p));
                    Ok(json!({"results": []}))
                },
                &mut Vec::new(),
                &mut |_| panic!("--yes asks nothing"),
            );
            r.map(|()| seen).map_err(|e| e.to_string())
        };
        let seen = run_args(&["stage", "--platform", "ios", "ios:24B8118", "-y"]).expect("stage");
        assert_eq!(
            (seen[0].0.as_str(), seen[0].1["platform"].clone(), seen[0].1["items"].clone()),
            ("tooling_stage", json!("ios"), json!(["ios:24B8118"]))
        );
        let seen = run_args(&["apply", "--platform", "ios", "--no-prewarm", "-y"]).expect("apply");
        assert_eq!((seen[0].1["platform"].clone(), seen[0].1["prewarm"].clone()), (json!("ios"), json!(false)));
        let seen = run_args(&["apply", "--platform", "ios", "-y"]).expect("apply");
        assert!(seen[0].1.get("prewarm").is_none());
        let seen = run_args(&["apply", "-y"]).expect("apply");
        assert!(seen[0].1.get("platform").is_none() && seen[0].1.get("prewarm").is_none());
        assert!(run_args(&["apply", "--no-prewarm", "-y"]).expect_err("android").contains("--platform ios"));
        assert!(run_args(&["stage", "--platform", "tvos"]).is_err());
        // #6185: `--os`, once or several times, or with commas; left out, no parameter is sent.
        assert!(seen_os(&run_args(&["stage", "--platform", "ios", "-y"])).is_null());
        assert_eq!(seen_os(&run_args(&["stage", "--platform", "ios", "--os", "ios", "ios:24B8118", "-y"])), json!(["ios"]));
        assert_eq!(seen_os(&run_args(&["list", "--os", "ios,tvos"])), json!(["ios", "tvos"]));
        assert_eq!(seen_os(&run_args(&["check", "--os", "ios", "--os", "watchos"])), json!(["ios", "watchos"]));
        assert_eq!(seen_os(&run_args(&["setup", "--plan", "--os", "ios"])), json!(["ios"]));
        assert!(run_args(&["stage", "--os", "ios", "-y"]).expect_err("android").contains("--platform ios"));
        assert!(run_args(&["setup", "--platform", "android", "--os", "ios", "--plan"]).expect_err("android").contains("`--os`"));
        assert!(run_args(&["list", "--os", "ipados"]).is_err());
    }

    #[test]
    fn xcode_list_prints_installed_with_blockers_and_the_available_releases() {
        let reply = json!({"source": "https://xcodereleases.com/data.json", "origin": "cache",
            "installed": [
                {"app": "/A/Xcode-16.2.app", "dir": "/A/Xcode-16.2.app/Contents/Developer", "version": "16.2", "removable": false,
                 "blocked_by": [{"why": "project_pin", "reason": "x"}, {"why": "in_use", "reason": "y"}]},
                {"app": "/A/Xcode-27.2.app", "dir": "d", "version": "27.2", "removable": true, "blocked_by": []}],
            "available": [{"name": "27.2", "build": "27C5", "date": "2026-11-01", "installed": true},
                          {"name": "27.3 Beta 2", "build": "27C5a", "date": null, "installed": false}]});
        let cmd = XcodeArgs {
            action: Some(XcodeAction::List { refresh: true, prerelease: true, limit: 5, json: false }),
            path: None,
            unpin: false,
            json: false,
        };
        let (out, calls) = printed(ToolingCmd::Xcode(cmd), reply);
        assert_eq!(calls, [("tooling_xcode".to_owned(), json!({"action": "list", "refresh": true, "prerelease": true, "limit": 5}))]);
        assert!(out.contains("16.2     /A/Xcode-16.2.app  [project_pin, in_use]"), "{out}");
        assert!(out.contains("/A/Xcode-27.2.app  [removable]"), "{out}");
        assert!(out.contains("27.2") && out.contains("(installed)") && out.contains("27.3 Beta 2"), "{out}");
    }

    #[test]
    fn xcode_remove_names_the_xcode_by_release_or_by_path() {
        let reply = json!({"removed": true, "app": "/A/Xcode-16.2.app", "trashed_to": "/h/.Trash/Xcode-16.2.app"});
        for (target, key) in [("16.2", "version"), ("/A/Xcode-16.2.app", "developer_dir")] {
            let cmd = XcodeArgs {
                action: Some(XcodeAction::Remove { target: target.into(), dry_run: false, json: false }),
                path: None,
                unpin: false,
                json: false,
            };
            let (out, calls) = printed(ToolingCmd::Xcode(cmd), reply.clone());
            assert_eq!(calls[0].1, json!({"action": "remove", key: target, "dry_run": false}));
            assert_eq!(out, "moved /A/Xcode-16.2.app to /h/.Trash/Xcode-16.2.app\n");
        }
    }

    #[test]
    fn xcode_install_sends_absolute_paths_and_says_what_is_left() {
        let cmd = |xip: Option<&str>, dir: Option<&str>| {
            ToolingCmd::Xcode(XcodeArgs {
                action: Some(XcodeAction::Install {
                    version: "27.2".into(),
                    xip: xip.map(PathBuf::from),
                    from: None,
                    xip_sha256: None,
                    wait_minutes: None,
                    dir: dir.map(PathBuf::from),
                    backend: None,
                    pin: false,
                    json: false,
                }),
                path: None,
                unpin: false,
                json: false,
            })
        };
        let mut reply = json!({"action": "install", "status": "installed", "app": "/A/Xcode-27.2.0.app", "version": "27.2", "build": "27C5",
            "sha256": "ab12", "pinned": false, "backend_used": "native", "next": "the license needs an administrator"});
        let (out, calls) = printed(cmd(Some("Xcode_27.2.xip"), Some("apps")), reply.clone());
        let here = std::env::current_dir().expect("directory");
        assert_eq!((&calls[0].1["xip"], &calls[0].1["dir"]), (&json!(here.join("Xcode_27.2.xip")), &json!(here.join("apps"))));
        assert_eq!((&calls[0].1["action"], &calls[0].1["version"]), (&json!("install"), &json!("27.2")));
        for want in ["installed Xcode 27.2 (27C5) in /A/Xcode-27.2.0.app", "ab12 (not compared", "native", "left    the license needs"] {
            assert!(out.contains(want), "{want}: {out}");
        }
        // An address goes as it was typed, and the project's file is named when it had the digest.
        let mut remote = cmd(None, None);
        if let ToolingCmd::Xcode(XcodeArgs { action: Some(XcodeAction::Install { from, .. }), .. }) = &mut remote {
            *from = Some("s3://farm/xcode/".into());
        }
        let mut pinned = reply.clone();
        (pinned["pinned"], pinned["digest_file"]) = (json!(true), json!("/p/.simee/tooling.toml"));
        let (out, calls) = printed(remote, pinned);
        assert_eq!((&calls[0].1["from"], &calls[0].1["xip"]), (&json!("s3://farm/xcode/"), &Value::Null));
        assert!(out.contains("ab12 (as /p/.simee/tooling.toml has it)"), "{out}");
        reply["status"] = json!("already_installed");
        let (out, calls) = printed(cmd(Some("Xcode_27.2.xip"), None), reply);
        assert!(calls[0].1["dir"].is_null());
        assert!(out.contains("already installed: /A/Xcode-27.2.0.app") && !out.contains("sha256"), "{out}");
        // Without a .xip simee gets it. One that isn't there yet says what to do, and fails: `install && build` stops.
        let waits = json!({"action": "install", "status": "needs_download", "version": "27.2", "next": "repeat this call"});
        for as_json in [false, true] {
            let mut cmd = cmd(None, None);
            if let ToolingCmd::Xcode(XcodeArgs { action: Some(XcodeAction::Install { json, .. }), .. }) = &mut cmd {
                *json = as_json;
            }
            let mut out = Vec::new();
            let mut call = |_: &str, p: Value| {
                assert!(p["xip"].is_null());
                Ok(waits.clone())
            };
            let e = run(cmd, &mut call, &mut out, &mut |_| panic!("nothing here asks")).expect_err("no Xcode yet");
            assert_eq!(e.downcast::<crate::perf_cli::CheckExit>().expect("its exit").code, 1);
            let out = String::from_utf8(out).expect("utf8");
            if as_json {
                assert_eq!(serde_json::from_str::<Value>(&out).expect("json"), waits);
            } else {
                assert_eq!(out, "Xcode 27.2 isn't installed yet (needs download): repeat this call\n");
            }
        }
    }

    #[test]
    fn what_may_get_an_xcode_runs_in_this_process() {
        assert!(gets_xcode("tooling_xcode", &json!({"action": "install", "version": "27.2", "xip": null})));
        assert!(gets_xcode("tooling_setup", &json!({"xcode": "27.2"})));
        assert!(!gets_xcode("tooling_setup", &json!({"platform": "android"})));
        assert!(!gets_xcode("tooling_setup_plan", &json!({"xcode": "27.2"})) && !gets_xcode("tooling_xcode", &json!({"action": "list"})));
    }

    #[test]
    fn progress_is_one_line_that_is_gone_at_the_end() {
        let screen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let status: Status = screen.clone();
        let r = told(&status, || Ok(json!(1))).expect("ran");
        assert_eq!((r, screen.borrow().as_slice()), (json!(1), &b"\r\x1b[2K"[..]));
    }

    #[test]
    fn xcode_prepare_prints_the_script_alone_or_says_what_needs_root() {
        let cmd = |print, json| {
            ToolingCmd::Xcode(XcodeArgs {
                action: Some(XcodeAction::Prepare { print, xcode: Some("27.2".into()), select: true, json }),
                path: None,
                unpin: false,
                json: false,
            })
        };
        let mut reply = json!({"prepare": "plan", "app": "/A/Xcode-27.2.0.app", "script": "#!/bin/sh\n:\n", "accept_flag": "--accept-license",
            "license": {"name": "Xcode and Apple SDKs Agreement", "license_id": "EA2002", "accepted": false, "text": "/A/License.rtf"},
            "first_launch_done": null, "next": "save it", "steps": [{"what": "accept the license"}]});
        let (out, calls) = printed(cmd(true, false), reply.clone());
        assert_eq!(out, "#!/bin/sh\n:\n", "only the script, so it can be saved");
        assert_eq!(calls, [("tooling_xcode".to_owned(), json!({"prepare": "plan", "version": "27.2", "select": true}))]);
        let (out, _) = printed(cmd(false, false), reply.clone());
        for want in [
            "Xcode and Apple SDKs Agreement (EA2002): not accepted",
            "first launch  unknown",
            "needs root    accept the license",
            "--accept-license",
        ] {
            assert!(out.contains(want), "{want}: {out}");
        }
        let mut none = reply.clone();
        none["script"] = json!(null);
        none["next"] = json!("/A/Xcode-27.2.0.app isn't in /Applications");
        assert!(printed(cmd(false, false), none).0.contains("no script: /A/Xcode-27.2.0.app isn't in /Applications"));
        reply["steps"] = json!([]);
        assert!(printed(cmd(false, false), reply).0.contains("nothing needs root"));
    }

    #[test]
    fn a_change_prints_its_warning() {
        let r = json!({"results": [{"id": "ios:23F77", "status": "installed", "reason": "xcodebuild installed it", "warning": "exit status: 70"}]});
        let mut out = Vec::new();
        print_change(&r, &mut out).expect("printed");
        let out = String::from_utf8(out).expect("text");
        assert!(out.contains("installed") && out.contains("warning: exit status: 70"), "{out}");
    }
}

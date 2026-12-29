//! The catalog snapshot a requirement resolves against: device types and AVD profiles (hardware),
//! simulator runtimes and Android system images (OS). A plain struct `sim-api` fills from
//! `catalog`; this module never reads the host.

use serde::{Deserialize, Serialize};

use super::family::{find_family, generation, unknown};
use super::{Precision, Refusal};
use crate::form_factor::FormFactor;
use crate::platform::{Platform, SubPlatform};

/// A simulator device type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceType {
    /// `com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro`.
    pub id: String,
    /// The product model, `iPhone18,1`.
    #[serde(default)]
    pub model_identifier: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub form_factor: FormFactor,
    /// Inclusive bounds on the runtime versions it runs; absent means unknown.
    #[serde(default)]
    pub min_os: Option<String>,
    #[serde(default)]
    pub max_os: Option<String>,
    /// False when the metadata is stale: it satisfies nothing.
    pub current: bool,
}

/// An AVD device profile (`pixel_9`), classified by form factor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvdProfile {
    pub id: String,
    /// `None`: unclassified, so it can't satisfy an archetype.
    #[serde(default)]
    pub form_factor: Option<FormFactor>,
    pub current: bool,
}

/// A simulator runtime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Runtime {
    pub id: String,
    /// `SubPlatform::Apple(Ios)` for iOS (iPads and CarPlay use it too), `WatchOs`, `TvOs`, ...
    pub sub_platform: SubPlatform,
    pub os_version: Option<String>,
    pub installed: bool,
    pub current: bool,
    /// The device types the runtime ships; when present, one missing from it is incompatible.
    #[serde(default)]
    pub supported_device_types: Option<Vec<String>>,
}

/// An Android system image.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemImage {
    /// `system-images;android-36;google_apis;arm64-v8a`.
    pub package: String,
    /// The release the image is, from the tag: `Mobile` for phone images, `WearOs`, `Tv`, ...
    pub sub_platform: SubPlatform,
    /// The release (`16`), absent when the API level is newer than the host's table.
    pub os_version: Option<String>,
    pub precision: Precision,
    pub api_level: u32,
    pub abi: String,
    pub flavor: String,
    pub installed: bool,
    pub current: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    /// Names this snapshot; stored with every requirement normalized against it.
    pub revision: String,
    #[serde(default)]
    pub device_types: Vec<DeviceType>,
    #[serde(default)]
    pub profiles: Vec<AvdProfile>,
    #[serde(default)]
    pub runtimes: Vec<Runtime>,
    #[serde(default)]
    pub system_images: Vec<SystemImage>,
    /// ABIs the host can run, best first; same-version ties rank these ahead of flavor.
    #[serde(default)]
    pub host_abis: Vec<String>,
    /// Whether the host's iOS simulators get real pushes ([`super::Host::simulators_get_push`]).
    #[serde(default)]
    pub ios_push: bool,
}

impl Catalog {
    /// An exact hardware name made canonical, with its form factor. On iOS the name is a device
    /// type identifier, a product model or an alias, and must name one current device type; on
    /// Android it is an installed, classified profile id.
    pub fn find_hardware(&self, platform: Platform, name: &str) -> Result<(String, FormFactor), Refusal> {
        const FIELD: Option<&str> = Some("hardware.exact");
        match platform {
            Platform::Ios => {
                let found: Vec<&DeviceType> = self
                    .device_types
                    .iter()
                    .filter(|d| d.id == name || d.model_identifier.as_deref() == Some(name) || d.aliases.iter().any(|a| a == name))
                    .collect();
                match found.as_slice() {
                    [] => Err(Refusal::unsupported(format!("{name:?} is not an installed simulator device type, model or alias"), FIELD)),
                    [d] if !d.current => Err(Refusal::unsupported(format!("{name:?} has stale catalog metadata"), FIELD)),
                    [d] => Ok((d.id.clone(), d.form_factor)),
                    _ => Err(Refusal::unsupported(format!("{name:?} names more than one simulator device type"), FIELD)),
                }
            }
            Platform::Android => {
                let found: Vec<&AvdProfile> = self.profiles.iter().filter(|p| p.id == name).collect();
                match found.as_slice() {
                    [] => {
                        let installed: Vec<&str> = self.profiles.iter().map(|p| p.id.as_str()).collect();
                        Err(Refusal::unsupported(
                            format!("Android profile {name:?} is not installed (installed: {})", installed.join(", ")),
                            FIELD,
                        ))
                    }
                    [p] if !p.current => Err(Refusal::unsupported(format!("Android profile {name:?} has stale catalog metadata"), FIELD)),
                    [AvdProfile { form_factor: None, .. }] => {
                        Err(Refusal::unsupported(format!("Android profile {name:?} has no form factor classification"), FIELD))
                    }
                    [AvdProfile { form_factor: Some(ff), id, .. }] => Ok((id.clone(), *ff)),
                    _ => Err(Refusal::unsupported(format!("Android profile {name:?} is duplicated in the catalog"), FIELD)),
                }
            }
        }
    }

    /// The newest current hardware of a family (`iPad mini`), with its form factor.
    pub fn newest_in_family(&self, platform: Platform, name: &str) -> Result<(String, FormFactor), Refusal> {
        let all: Vec<(&str, &str, FormFactor)> = match platform {
            Platform::Ios => {
                let current = self.device_types.iter().filter(|d| d.current);
                current.map(|d| (d.id.as_str(), d.model_identifier.as_deref().unwrap_or_default(), d.form_factor)).collect()
            }
            Platform::Android => {
                let current = self.profiles.iter().filter(|p| p.current);
                current.filter_map(|p| Some((p.id.as_str(), "", p.form_factor?))).collect()
            }
        };
        let newest = all
            .iter()
            .filter(|(id, ..)| find_family(platform, id, name).is_some())
            .max_by_key(|(id, model, _)| generation(platform, id, model));
        newest.map(|(id, _, ff)| ((*id).to_owned(), *ff)).ok_or_else(|| unknown(platform, name, all.iter().map(|(id, ..)| *id)))
    }

    pub(super) fn device_type(&self, id: &str) -> Option<&DeviceType> {
        self.device_types.iter().find(|d| d.id == id)
    }
}

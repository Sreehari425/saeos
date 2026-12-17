use super::{CONFIG, ConfigValues, Module, default_values, write_outputs};
use std::error::Error;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs};

fn parse_seed(input: &str) -> Result<u32, &'static str> {
    let (digits, radix) = match input
        .strip_prefix("0x")
        .or_else(|| input.strip_prefix("0X"))
    {
        Some(hex) => (hex, 16),
        None => (input, 10),
    };
    const INVALID: &str =
        "KCONFIG_SEED must be an unsigned 32-bit decimal or 0x hexadecimal integer";
    if digits.starts_with('+') {
        return Err(INVALID);
    }
    u32::from_str_radix(digits, radix).map_err(|_| INVALID)
}

fn random_values(modules: &[Module], seed: u32) -> ConfigValues {
    let mut values = default_values(modules);
    let mut state = u64::from(seed);
    // Both maps are BTreeMaps. Assign one SplitMix64 high bit per option
    // in lexical order, independent of discovery order and the host platform.
    for enabled in values.values_mut().flat_map(|options| options.values_mut()) {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        *enabled = (z >> 63) != 0;
    }
    values
}

pub(super) fn generate(root: &Path, modules: &[Module]) -> Result<(), Box<dyn Error>> {
    let seed = match env::var("KCONFIG_SEED") {
        Ok(input) => parse_seed(&input)?,
        Err(env::VarError::NotPresent) => {
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros() as u32
        }
        Err(error) => return Err(error.into()),
    };
    write_random(root, modules, seed)
}

fn write_random(root: &Path, modules: &[Module], seed: u32) -> Result<(), Box<dyn Error>> {
    println!("KCONFIG_SEED=0x{seed:08X}");
    let values = random_values(modules, seed);
    let active = root.join(CONFIG);
    if active.try_exists()? {
        fs::copy(active, root.join(".config.old"))?;
    }
    write_outputs(root, modules, &values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_u32_literals() {
        assert_eq!(parse_seed("0"), Ok(0));
        assert_eq!(parse_seed("4294967295"), Ok(u32::MAX));
        assert_eq!(parse_seed("0XDEADBEEF"), Ok(0xdead_beef));
        for input in [
            "",
            "-1",
            "+1",
            " 1",
            "0x",
            "0x+2",
            "0x100000000",
            "4294967296",
        ] {
            assert!(parse_seed(input).is_err(), "{input}");
        }
    }

    #[test]
    fn replay_replaces_both_outputs_and_keeps_the_previous_config() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let modules = crate::discover_modules(&repo).unwrap();
        let root = env::temp_dir().join(format!("ratconf-replay-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let active = root.join(CONFIG);
        let cargo = root.join(crate::CARGO_CONFIG);
        let backup = root.join(".config.old");
        write_random(&root, &modules, 42).unwrap();
        assert!(!backup.exists());
        let first = fs::read(&active).unwrap();
        let features = fs::read(&cargo).unwrap();
        write_random(&root, &modules, 7).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), first);
        assert_ne!(fs::read(&active).unwrap(), first);
        write_random(&root, &modules, 42).unwrap();
        crate::olddefconfig(&root, &modules).unwrap();
        assert_eq!(fs::read(&active).unwrap(), first);
        assert_eq!(fs::read(&cargo).unwrap(), features);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stable_across_discovery_order() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut modules = crate::discover_modules(&root).unwrap();
        let expected = random_values(&modules, 0);
        modules.reverse();
        for module in &mut modules {
            module.options.reverse();
        }
        assert_eq!(random_values(&modules, 0), expected);
        assert_ne!(random_values(&modules, 1), expected);
        assert!(expected["kernel.testing"].contains_key("boot_test"));
    }
}

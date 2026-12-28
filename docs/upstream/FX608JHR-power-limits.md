# Upstream request: power limits for ASUS TUF Gaming F16 FX608JHR

Draft text, ready to adapt. Nothing here has been sent. The numeric limits are
deliberately left blank: they must come from measured or vendor-provided
values, never from guesses.

## Where to send it

- asus-linux issue tracker (asusctl / asusd): https://gitlab.com/asus-linux/asusctl/-/issues
- Linux platform-drivers-x86 mailing list (driver `asus-armoury`), with the
  maintainers of that driver on Cc (see `scripts/get_maintainer.pl
  drivers/platform/x86/asus-armoury.c` in the kernel tree you test against).

## Issue text

**Title:** asus-armoury: no power-limit table entry for ASUS TUF Gaming F16 FX608JHR (all PPT/NV attributes return ENODEV)

**Hardware**

- Product: ASUS TUF Gaming F16 FX608JHR_FX608JHR
- DMI board name: `FX608JHR`
- BIOS: `FX608JHR.309` (2025-11-03)
- CPU / GPU: Intel Core i7-14650HX, NVIDIA GeForce RTX 5050 Laptop GPU
  (hybrid graphics, supergfxd 5.2.7)

**Software**

- Kernel: 7.0.13-3-liquorix-amd64 (`CONFIG_ASUS_ARMOURY=m`, `CONFIG_ASUS_WMI=m`,
  `CONFIG_ASUS_WMI_DEPRECATED_ATTRS=y`, `CONFIG_ASUS_NB_WMI=m`; modules
  `asus_armoury`, `asus_wmi`, `asus_nb_wmi` loaded)
- Control software: `asusius 1.7.0` release build in direct `/sys` standalone
  mode (`asusd` inactive and masked on this host as of 2026-12-28; previously
  tested with `asusd 6.3.5`); hybrid graphics managed by `supergfxd 5.2.7`

**What happens**

The attribute directories exist under
`/sys/class/firmware-attributes/asus-armoury/attributes/` for `ppt_pl1_spl`,
`ppt_pl2_sppt`, `nv_dynamic_boost`, `nv_temp_target`, `nv_tgp` and
`nv_base_tgp`. `ppt_pl3_fppt` is not created at all.

- For `ppt_pl1_spl`, `ppt_pl2_sppt`, `nv_dynamic_boost`, `nv_temp_target`, and
  `nv_tgp`: `display_name`, `type` (`integer`), and `scalar_increment` (`1`)
  can be read, while reading `current_value`, `min_value`, `max_value`, or
  `default_value` fails with `No such device` (ENODEV).
- For `nv_base_tgp`: `display_name` (`Read the base TGP value`), `type`
  (`integer`), and `current_value` exist, and `current_value` reads `0`
  (no `min_value`, `max_value`, or `default_value` files are exposed).

Previously, with `asusd 6.3.5` running, `asusd` logged
`Failed to read: Io(Os { code: 19, kind: Uncategorized, message: "No such device" })`
and reported `-1` for min, max and default over D-Bus. With `asusd` inactive
and masked (rechecked 2026-12-28 against the `v1.7.0` standalone `/sys` code),
direct sysfs reads observe the same kernel `ENODEV` responses without `asusd`.

Working attributes verified on 2026-12-28: `charge_mode` (`enumeration`,
`0;1;2`, current `1`), `dgpu_disable` (`enumeration`, `0;1`, current `0`),
`gpu_mux_mode` (`enumeration`, `0;1`, current `1`), `panel_overdrive`
(`enumeration`, `0;1`, current `1`), and `screen_auto_brightness`
(`enumeration`, `0;1`, current `0`), with `pending_reboot` reading `0`.

**Analysis**

The driver keys its per-model limits table on the DMI board name. A board
without an entry gets no limits structure, so the show handlers return ENODEV.
`FX608JHR` has no entry in the tree I could inspect (a sibling board,
`FX608JPR`, was proposed in a June 2026 series; the match is exact so it does
not cover this model).

Rechecked 2026-11-01 against the upstream [asus-armoury model table](https://github.com/torvalds/linux/blob/master/drivers/platform/x86/asus-armoury.h):
no `FX608JHR` match was present. Rechecked live hardware 2026-12-28 on
`7.0.13-3-liquorix-amd64` with `asusd` inactive/masked: the five PPT/NV
attributes still return `ENODEV` and `nv_base_tgp/current_value` reads `0`.
These are dated observations; retest after a kernel update.

**Request**

Please add a power-limit entry for board `FX608JHR`, or tell me which
measurements you need from this machine to produce one (I can run read-only
probes and, on request, tests on this hardware). Values should come from ASUS
reference data or the BIOS, not from another model.

## Patch sketch (limits intentionally unfilled)

The exact field names must follow the current `asus-armoury.h` of the tree it
is sent against. Structure only:

```c
{
	.matches = {
		DMI_MATCH(DMI_BOARD_NAME, "FX608JHR"),
	},
	.driver_data = &(struct power_data) {
		.ac_data = &(struct power_limits) {
			.ppt_pl1_spl_min = /* from vendor data */,
			.ppt_pl1_spl_max = /* from vendor data */,
			.ppt_pl2_sppt_min = /* from vendor data */,
			.ppt_pl2_sppt_max = /* from vendor data */,
			.nv_dynamic_boost_min = /* from vendor data */,
			.nv_dynamic_boost_max = /* from vendor data */,
			.nv_temp_target_min = /* from vendor data */,
			.nv_temp_target_max = /* from vendor data */,
		},
		/* .dc_data likewise, if the model has separate battery limits */
	},
},
```

Signed-off-by and the commit message belong to whoever submits it.

## Evidence to attach

```bash
cat /sys/class/dmi/id/{board_name,bios_version,bios_date,product_name}
uname -r
# Run with the installed v1.7.0 (or built target/release/asusius) binary:
asusius --version && asusius capabilities --json
systemctl is-active asusd; systemctl is-enabled asusd
cat /sys/class/firmware-attributes/asus-armoury/attributes/pending_reboot
for a in ppt_pl1_spl ppt_pl2_sppt nv_dynamic_boost nv_temp_target nv_tgp nv_base_tgp; do
  p="/sys/class/firmware-attributes/asus-armoury/attributes/$a"
  echo "== $a"; ls "$p"
  for leaf in display_name type scalar_increment current_value min_value max_value default_value; do
    [ -e "$p/$leaf" ] && printf '  %s: %s\n' "$leaf" "$(cat "$p/$leaf" 2>&1 || true)"
  done
done
# Optional (only when asusd is installed and active):
# journalctl -u asusd --no-pager -n 80
# busctl --system introspect xyz.ljones.Asusd /xyz/ljones/asus_armoury/ppt_pl1_spl
```

## How asusius behaves until this is fixed

The Performance page does not show sliders when the firmware reports no
minimum and maximum. It explains why, and it never writes a guessed value.
Once the kernel exposes real limits, the same page shows them with the
firmware's own bounds as hard limits, with no code change.

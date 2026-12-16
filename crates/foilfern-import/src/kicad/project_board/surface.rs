//! Surface openings on a KiCad board. Board and individual via
//! tenting have no equivalent in the upstream library-only importer.
//! Keep pad overrides in the footprints and the fallback in board rules.

use foilfern_core::types::MaskConfig;

use super::*;

type Faces = [Option<bool>; 2];

fn tenting(node: &SExpression) -> Result<Faces> {
    let Some(field) = node.child("tenting") else {
        return Ok([None; 2]);
    };
    let mut result = [None; 2];
    let mut legacy = false;
    for name in field
        .children()
        .iter()
        .filter(|n| n.is_token() || n.is_string())
    {
        legacy = true;
        match name.value()? {
            "front" => result[0] = Some(true),
            "back" => result[1] = Some(true),
            "none" => result = [None; 2],
            _ => return Err(invalid("Unsupported legacy KiCad via tenting value.")),
        }
    }
    for (i, key) in ["front/@0", "back/@0"].into_iter().enumerate() {
        if let Some(value) = field.child(key) {
            if legacy {
                return Err(invalid("Mixed legacy and nested KiCad via tenting values."));
            }
            result[i] = match value.value()? {
                "yes" => Some(true),
                "no" => Some(false),
                "none" => None,
                _ => return Err(invalid("Unsupported KiCad via tenting value.")),
            };
        }
    }
    Ok(result)
}

#[derive(Clone, Copy)]
pub(super) struct ViaMasks {
    tented: [bool; 2],
}

impl ViaMasks {
    pub(super) fn new(board: &BoardSource) -> Result<Self> {
        let Some(setup) = board.root.child("setup") else {
            return Ok(Self { tented: [false; 2] });
        };
        let both = setup
            .child("pcbplotparams/viasonmask/@0")
            .is_some_and(|v| matches!(v.value(), Ok("false" | "no")));
        let tented = if setup.child("tenting").is_some() {
            tenting(setup)?.map(|t| t.unwrap_or(false))
        } else {
            [both; 2]
        };
        Ok(Self { tented })
    }
    pub(super) fn exposure(
        self,
        via: &SExpression,
        start: Layer,
        end: Layer,
    ) -> Result<(MaskConfig, bool)> {
        let [a, b] = tenting(via)?;
        let front = a.unwrap_or(self.tented[0]);
        let back = b.unwrap_or(self.tented[1]);
        let asymmetric = start.is_top() && end.is_bottom() && front != back;
        let closed = (!start.is_top() || front) && (!end.is_bottom() || back);
        Ok((
            if closed {
                MaskConfig::Off
            } else {
                MaskConfig::Automatic
            },
            asymmetric,
        ))
    }
}

fn constant(value: f64) -> Result<BoundedUnsignedRatio> {
    let v = unsigned(value)?;
    Ok(BoundedUnsignedRatio::new(
        UnsignedRatio::new(Ratio::new(0))?,
        v,
        v,
    )?)
}

impl BoardSource {
    pub(super) fn apply_surface_rules(
        &self,
        settings: &mut BoardSettings,
        log: &MessageLogger<'_>,
    ) -> Result<()> {
        let masks = ViaMasks::new(self)?;
        let rules = &mut settings.design_rules;
        // Off can still produce a drill-sized opening above the native
        // threshold. Retain the requested tenting for the default drill
        // and for larger explicitly covered source drills.
        let mut maximum = rules.stop_mask_max_via_drill_diameter();
        if masks.tented == [true, true] {
            maximum = maximum.max(UnsignedLength::new(*rules.default_via_drill_diameter())?);
        }
        if matches!(
            self.routing,
            super::super::BoardRouting::Preserve | super::super::BoardRouting::RerouteThermal
        ) {
            for via in self.root.children_named("via") {
                let start = copper_layer(via.required_child("layers/@0")?.value()?)?;
                let end = copper_layer(via.required_child("layers/@1")?.value()?)?;
                if masks.exposure(via, start, end)?.0 == MaskConfig::Off {
                    let drill = via
                        .child("drill/@0")
                        .map(f64::from_sexpression)
                        .transpose()?
                        .map(unsigned)
                        .transpose()?
                        .unwrap_or(UnsignedLength::new(*rules.default_via_drill_diameter())?);
                    maximum = maximum.max(drill);
                }
            }
        }
        rules.set_stop_mask_max_via_drill_diameter(maximum);
        let Some(setup) = self.root.child("setup") else {
            return Ok(());
        };
        // KiCad writes zero mask expansion explicitly and omits the
        // paste fields when both offsets are zero.
        if let Some(node) = setup.child("pad_to_mask_clearance/@0") {
            let value = f64::from_sexpression(node)?;
            if value >= 0.0 {
                rules.set_stop_mask_clearance(constant(value)?);
            } else {
                log.warning(
                    "A negative board-wide KiCad mask expansion cannot be a native unsigned rule.",
                );
            }
            let paste = setup
                .child("pad_to_paste_clearance/@0")
                .map(f64::from_sexpression)
                .transpose()?
                .unwrap_or(0.0);
            let ratio = setup
                .child("pad_to_paste_clearance_ratio/@0")
                .map(f64::from_sexpression)
                .transpose()?
                .unwrap_or(0.0);
            if paste <= 0.0 && ratio == 0.0 {
                rules.set_solder_paste_clearance(constant(-paste)?);
            } else {
                log.warning("Check the KiCad board's positive or proportional paste adjustment. Native paste rules use reductions.");
            }
        }
        Ok(())
    }
}

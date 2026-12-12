# Esk8 Remote schematic

**Main** covers the bare nRF52840, clocks and radio. **Power** covers the charger, AXP2101 power path and 3.3 V rail. **Controls** covers the display, trigger, buttons and SWD. J4–J11 use plated 2.54 mm through-hole contacts. Their headers are marked DNP for direct soldering or a programming fixture.

## Power and startup

- J2 is a keyed 5 V charge input, pin 1 positive and pin 2 ground. Use a regulated 1.5 A source. J3 takes a protected 1S Li-ion/LiPo pack with pin 1 BAT, pin 2 TS and pin 3 ground. Use a thermally coupled 10 kΩ NTC and verify the harness polarity independently of lead colors.
- The AXP2101 QFN40 circuit follows the X-Powers application drawing, including the VMID–VSYS tie, two 22 µF VSYS capacitors, input and LDO bypass, and switch/feedback networks. DCDC2–DCDC5 power no peripherals. Keep GPIO1 in its factory function and confirm the DCDC5 configuration. The reference leaves L15 unspecified, so it starts at 1 µH, as on the other 1.5 MHz converters. J4 shorts PWRON to ground through a normally open switch. PWRON has an internal pull-up.
- U3 makes 3.3 V from VSYS. With R24 installed, DCDC1 drives U3's enable and the PMIC controls on/off. DCDC1's 1.5–3.4 V programmable range clears U3's 1.0 V high threshold, but its enable, voltage and startup sequence depend on eFuse settings. The public C3036461 listing does not identify that profile. Confirm battery-only key start, charger insertion behavior and DCDC1 startup on the purchased lot. For bench access, remove R24 and fit R25 to enable U3 whenever VSYS is present. Fit only one link.
- The charger can run before firmware starts. The datasheet gives 4.2 V and 125 mA precharge, and describes 300 mA fast charge as typical. Registers 0x62 and 0x50 show factory-programmed fast-charge and TS settings. Verify those settings and charge suspension with a simulated hot, cold or open thermistor before connecting a cell. In firmware, configure pack-specific limits and suspend operation as battery voltage approaches U3 dropout. Start low-battery validation at 3.45 V under load and check against the actual display and trigger requirements.

## MCU and contacts

U1 uses the QIAA aQFN73 pinout and Nordic configuration 6, with VDDH tied to all five VDD balls, internal LDO mode and USB VBUS grounded. DEC4/B5 and DEC6/E24 share a 1 µF bypass. C8 is available for DEC5 on Dxx and earlier, with Fxx or later assumed for the default build. Y1 uses an 8 pF, 32 MHz ABM11W with grounded case pads and 12 pF starting loads. Use the calibrated LFRC. J1 takes a 50 Ω 2.4 GHz antenna. The Nordic 0.8 pF / 4.7 nH / 0.5 pF match is a layout starting point, with C13 reserved for tuning.

| Interface | Contacts and firmware assignment (GPIO/ball) |
| --- | --- |
| PMIC | SDA P0.26/G1, SCL P0.27/H2, IRQ P0.08/N1. Use 7-bit I²C address 0x34 (0x68/0x69 on the wire), 2.2 kΩ bus pull-ups and a 4.7 kΩ IRQ pull-up to 3.3 V. The datasheet specifies bus thresholds at 1.8 V. The CoreS3 circuit corroborates 3.3 V I²C use. |
| SSD1306 module | J5 pins 1–4 are GND, 3.3 V, SCL P0.07/M2 and SDA P0.06/L1. Use a 3.3 V four-pin I²C module with its own OLED bias circuitry. Check pin order, module pull-ups and 0x3C/0x3D addressing. Start both buses at 100 kHz. |
| Hall or pot | J6 pins 1–3 are 3.3 V, analog out/wiper and GND. Fit one ratiometric analog Hall sensor such as the DRV5055, or one 10 kΩ linear pot. R52/C52 filter AIN2 on P0.04/J1 and R53 pulls an open input low. For a pot, 1 kΩ at each end in the harness reserves out-of-range fault bands. Use SAADC gain 1/6 and the 0.6 V reference. Calibrate neutral and range, and check for open, short and stale readings before arming. Plausible in-range faults require separate detection. |
| Buttons | J7–J10 pin 1 is active-low, pin 2 is ground. GPIOs A–D are P1.08/P2, P1.09/R1, P0.11/T2 and P0.12/U1. J4 is the separate PMIC key. |
| SWD | J11 pins 1–5 are VTref sense, SWDIO/AC24, GND, SWDCLK/AA24 and reset P0.18/AC13. Enable pin reset in UICR. |

## Parts, checks and handoff

The project retains LCSC identities for U1, U2, U3, J1 and J2. Exact supplier imports for Y1 and J3 failed on unsupported footprint primitives. Y1 uses the KiCad 2016 four-pad crystal device with the Abracon MPN recorded, and its STEP import failed. J3 uses the KiCad JST PH device with its JST MPN recorded. The Bourns SRP4020TA-1R0M supplier import failed on a malformed primitive. L11–L15 use the Bourns land pattern with the MPN recorded. L1 retains a generic 0402 RF inductor footprint after exact imports failed. Select its RF grade and validate the RF, crystal and imported package land patterns at layout.

The DEC1 anchor placed and wired C1 successfully. DEC4/DEC6, the clock and the RF match required branching and fixed geometry. A capacitors-only VSYS block preview with automatic wires passed. The explicit bank kept the pin labels aligned with their capacitors and the ground symbol on the branch. Explicit stepped wiring also avoided crossings at the OLED connector and the PMIC pull-ups.

All three saved sheets were inspected as full renders and close-ups. Foilfern reported no overlaps, wire defects or unwired assigned pins. The saved netlist was checked against all 50 expected nets and 48 explicit no-connects. The nRF 74-pad map including the die pad, AXP2101 41-pad map including EP, and U3 and Y1 pin maps were checked against manufacturer tables. Native ERC ran with zero errors and warnings and returned partial coverage because supplier pin roles and requirements are incomplete. PCB layout, RF and charging measurements, trigger validation, firmware and receiver link-loss behavior remain to be verified.

## Sources

- Nordic Semiconductor nRF52840 Product Specification v1.11, §5.4 and §7.1.1, §7.3.6 configuration 6 and §8. [Nordic documentation](https://docs.nordicsemi.com/r/bundle/ps_nrf52840/) · [Manufacturer PDF via LCSC](https://datasheet.lcsc.com/datasheet/pdf/bed1abb9fbc0bd0d38d588639838e545.pdf)
- X-Powers AXP2101 datasheet, §4–7 including Fig. 7-1 and startup and charge registers. M5Stack CoreS3 sheets 1–2 corroborate 3.3 V PMIC bus pull-ups. [X-Powers PDF via LCSC](https://datasheet.lcsc.com/datasheet/pdf/4f32bb3c83a61e426b4e09c536b24324.pdf) · [CoreS3 schematic](https://m5stack-doc.oss-cn-shenzhen.aliyuncs.com/490/Sch_M5_CoreS3_v1.0.pdf)
- Component references. [TI TLV755P](https://www.ti.com/lit/ds/symlink/tlv755p.pdf) · [Abracon ABM11W](https://abracon.com/Resonators/ABM11W.pdf) · [Bourns SRP4020TA](https://www.bourns.com/docs/product-datasheets/srp4020ta.pdf) · [JST PH](https://www.jst-mfg.com/product/pdf/eng/ePH.pdf) · [TI DRV5055](https://www.ti.com/lit/ds/symlink/drv5055.pdf) · [Solomon Systech SSD1306](https://cdn-shop.adafruit.com/datasheets/SSD1306.pdf)
- Supplier CAD provenance. [JLCEDA](https://lceda.cn/) · [EasyEDA](https://easyeda.com/)

Completed and saved the **three-page native Foilfern schematic**.

- [Esk8_Remote.lpp](project/Esk8_Remote.lpp)
- [Design notes and references](design-notes.md)

The design includes the bare nRF52840, AXP2101, battery charging, RF matching and antenna connector, SWD programming, SSD1306 solder contacts, four optional buttons, a dedicated power button, and a shared Hall sensor or potentiometer trigger input.

**Verification passed** for all 82 components and 50 nets. ERC reported zero errors and warnings. Rendered-page inspections and independent pin-mapping checks also passed.

**Remaining engineering checks**

- Confirm the AXP2101 linear-charger variant and factory-programmed 3.3 V startup settings before assembly.
- Finalize power-inductor purchasing and footprints. The supplier import failed, so generic 1210 devices are presently selected.
- Validate charging, RF performance, trigger calibration and fail-safe behavior on hardware.

PCB placement, routing and fabrication remain for the next stage.
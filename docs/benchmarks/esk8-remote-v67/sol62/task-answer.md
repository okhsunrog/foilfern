Saved the three-sheet [LibrePCB schematic](/home/okhsunrog/tmp_zfs/codex_tmp/foilfern-remote-v67/sol62/case/project/Esk8_Remote.lpp) and [design notes](/home/okhsunrog/tmp_zfs/codex_tmp/foilfern-remote-v67/sol62/case/design-notes.md).

The design includes the bare nRF52840 with clock, RF matching and antenna connections, AXP2101 single-cell charging, SSD1306 I²C solder contacts, four GPIO buttons, a dedicated PMIC power key, and a shared input for either an analog Hall sensor or a potentiometer. It also includes SWD programming contacts.

I verified the IC package pin maps and all 50 saved nets, and inspected each sheet at full-page and close-up scale. Foilfern reported no overlaps or wire defects. Native ERC found zero errors or warnings, with partial coverage because the imported parts lack complete pin-role metadata.

The purchased AXP2101 lot still needs startup and charging verification. The schematic includes a normally unpopulated bypass for bench bring-up. Final RF part selection, PCB layout, firmware and hardware testing remain for later stages.
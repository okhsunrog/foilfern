# Esk8 Remote · schematic

`project/Esk8_Remote.lpp` contains Main (radio), Power and Controls. No PCB yet.

## Before ordering or powering

**Specify the five-buck [linear AXP2101](https://www.x-powers.com/en.php/Info/product_detail/article_id/94).** C3036461 links to its datasheet but does not prove lot configuration. The [switching variant](https://www.x-powers.com/en.php/Info/product_detail/article_id/95) connects SW through an inductor to VSYS and is incompatible.

- Follow [X-Powers, AXP2101](https://datasheet.lcsc.com/datasheet/pdf/4f32bb3c83a61e426b4e09c536b24324.pdf), Table 4-1, §§6.3–6.7 and Fig. 7-1. Confirm Fig. 7-1 with the supplier before fitting R13 (0 Ω, ≥3 A). Its crowded VMID drawing shows a VSYS tie. C29 adds local bypass. SW drives L6, pin 32 is FB5. All five loops and LDO capacitors are fitted. Ground pin 3 and EP41.
- Require TWSI and PWRON mode. Holding J5 past ONLEVEL must start DCDC1 at 3.3 V without firmware (eFuse defaults 80h bit 0 set, 82h[4:0] = 0x12). Verify with R4 open before fitting it. Disable unused adjustable rails. Allow 150 mA total. Check buck dropout and inhibit operation below 3.5 V loaded cell voltage.
- Current-limited 5 V / 2 A adapter and protected 1S Li-ion rated for ≥1 A charging, 10 kΩ pack NTC at 25 °C to negative. Verify autonomous charging with a cell simulator first. Check 4.2 V, 300 mA target, TS protection at 50 µA and thermal cutoffs (18h, 50h, 54h–57h, 62h, 64h).

## Contacts in pad order

| Ref | Connections and use |
|---|---|
| J1 | U.FL, ground / RF / ground. External 50 Ω 2.4 GHz antenna. |
| J2 | GND, reset P0.18, 3V3 sense, SWDCLK, SWDIO. Configure UICR reset. |
| J3 / J4 / J5 | 5 V, GND / BAT+, NTC, GND / PWRON, GND. Momentary normally open key. |
| J6 | GND, 3V3, SCL P0.27, SDA P0.26. Complete 3.3 V SSD1306 module with onboard reset. |
| J7 | 3V3, signal, GND. One ratiometric linear Hall sensor or 10 kΩ pot. P0.04/AIN2 via 1 kΩ, 100 nF, 100 kΩ pull-down. |
| J8–J11 | Each signal then GND. P0.07, P0.08, P0.11, P0.12 respectively. Active low, 47 kΩ and 10 nF. Leave spare pairs open. |

J2–J11 use 2.54 mm pitch. Keep leads short. Use 100 kHz open-drain I²C. U2 SCK40/SDA39 at 0x34 (0x68/69 wire bytes), IRQ38 to P0.06 with 4.7 kΩ pull-up. [SSD1306 §8.1.5](https://cdn-shop.adafruit.com/datasheets/SSD1306.pdf) gives 0x3C/3D. R5/R6 pull to 3V3 through 2.2 kΩ (~1.5 mA low). Avoid parallel module pulls. Verify sink drive, rise time and PMIC 3.3 V compatibility (thresholds characterized at 1.8 V).

SAADC VDD/4 reference, 1/4 gain. Calibrate inside rails. Require neutral before arming, reject rail faults and test receiver timeout. A single channel misses some faults. No ride safety validation.

## Radio and parts

[Nordic PS v1.1 via C1851953](https://datasheet.lcsc.com/datasheet/pdf/1708b75b965642656345110fab2f94ba.pdf) (Nordic viewer blocked), Tables 142/144/159 and Fig. 215, QIAA configuration 6. VDDH joins all VDDs, VBUS is grounded, both DC/DCs and USB stay disabled. B5/E24 share 1 µF. Use calibrated LFRC. Follow Nordic RF geometry, C0G matching and high-Q L1. Tune in the enclosure.

[X1 C9009](https://datasheet.lcsc.com/datasheet/pdf/a84bd8d530dd46e4b0f6d0ee59d8a89c.pdf) uses pads 1/3 and grounded 2/4. [Listing](https://www.lcsc.com/product-detail/C9009.html) specifies 12 pF load, 40 Ω ESR. Start with 20 pF C0G each assuming 4 pF pin plus PCB per side (§5.4). Measure frequency and startup. [J1 C88373 p.3](https://datasheet.lcsc.com/datasheet/pdf/ed724b9ee28536c28fee4171a29923cc.pdf) confirms center signal. U1, U2, X1 and J1 retain supplier selections from the [JLCEDA](https://lceda.cn/) / [EasyEDA](https://easyeda.com/) Official Library.

C285915 import failed on an invalid coordinate. L2–L6 use generic 1210 devices. Select shielded 1 µH, ≥3 A saturation. [HEI322512A-1R0M-Q8](https://www.lcsc.com/product-detail/C285915.html) needs land review against its different recommended pads. Check 10 V ceramic bypass capacitance under bias.

## Verification

Reopened 82 symbols, 50 nets. Structural ERC clean, imported passive roles limit coverage. Checked package maps, orientations, 238 wired pins and 47 explicit opens (`work/verify.py`). Reviewed sheets and close-ups. Zero overlaps, crossings or geometry defects.

Anchors placed C5/C9/C12. C15 conflicted with ground wiring. Used explicit DEC46 and feedback paths for pin alignment instead of block packing. Automatic groups worked on keys and wiper. Explicit trigger branches removed jogs. X1’s diagonal pins prevented automatic styling. Adjusted embedded artwork and text only.

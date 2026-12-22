# VXE R1 SE+ via 1K dongle (VID 0x373B / PID 0x1085): HID protocol extracted from ATK HUB v3.2.37

Every fact below comes from the shipped bundles. Source locations refer to the minified files. Line numbers refer to a
brace/semicolon-split copy of `main/static/filter-BBP-ukXM.js`, which you can rebuild with any JS formatter.
Anything not found in the bundles is marked **UNCONFIRMED**.

Line references added in the 2026-12-21 audit (marked `L####`) point into split copies made with
`sed -E 's/;/;\n/g; s/\{/{\n/g; s/\}/}\n/g' <bundle>.js`; expect +-25 lines of drift against other splitters, and +-10 for the
`useDevice-DQmTSTNT.js` UI-gating references. Function and class names are the stable anchors.

The app uses **WebHID** in the renderer: `navigator.hid`, `HIDDevice.sendReport`, `oninputreport`. The
`node-hid` package in `app/node_modules` is **not** used by this controller.

---

## 1. Device identification

### 1.1 Dongle filter entry
`main/static/filter-BBP-ukXM.js`, array `ws` (controller `rs`, `solutionProvider: COMPX`, `deviceType: MOUSE`):

```js
{vendorId:14139,productId:4229,usagePage:65284,usage:2,receiver:!0,custom:{name:"Wireless mouse 1k dongle  "}}
```

| Field | Value |
|---|---|
| VID | `0x373B` (14139) |
| PID | `0x1085` (4229) |
| HID usage page / usage | `0xFF04` / `0x02` (vendor-defined collection). On Linux, choose the hidraw node whose report descriptor has this collection. |
| `receiver` | `true`: this is a dongle, and the mouse model is resolved at runtime |
| Controller class | `rs` (extends `es`, which extends `R` from `base-hid-device-CX2GtNyE.js`). Internal name `Qt="compx"` |
| Default sensor until CID/MID is read | `PAW3950Ultra` (`rs` constructor) |

### 1.2 Resolving the model behind the dongle
The dongle entry carries no model data. The app sends **GetMouseCIDMID (0x10)** and uses the key `"cid,mid"` to look the model up
in `CompxFiltersCustomMap` (`Ps`). `Ps` is built from every non-receiver filter in `Ms`. The result sets `this.sensor` and
`this.custom.deviceFeatures`. Several R1 SE+ entries exist in that map:

| `mouseCidMid` | name in bundle | sensor | native PID (wired/own dongle) | `deviceFeatures` overrides in the bundle |
|---|---|---|---|---|
| `2,31`  | VXE R1SE+        | PAW3395SE | 0x3554:0xF58F | **none** (`firmwareMark:"r1-se+"`, `identifyByCidMid:true`) |
| `2,32`  | VXE R1SE+        | PAW3395SE | 0x3554:0xF58F | none |
| `2,116` | VXE R1SE+        | PAW3395SE | 0x3554:0xF58F | none |
| `2,130` | VXE R1SE+ Silent | PAW3395SE | 0x373B:0x12BF | `FarDistance:false` |
| `2,136` | VXE R1SE+        | CORE26K   | 0x373B:0x1358 | none |
| `2,137` | VXE R1SE+ Silent | CORE26K   | 0x373B:0x1359 | `SensorAngle:false` |

> **Correction (2026-12-21 audit).** Earlier revisions of this file listed `FarDistance, DpiRgb` as disabled for `2,31/2,32/2,116`
> and `SensorAngle` for `2,136`. The bundle text says otherwise: the three PAW3395SE entries
> (`filter-BBP-ukXM.js` split copy L3735-3746) carry **no `deviceFeatures` at all**, `2,136` (L4704) has none, and only `2,130`
> (FarDistance, L3718) and `2,137` (SensorAngle, L4712) have an override. What a missing override means depends on the
> per-feature default in §1.3.

**UNCONFIRMED:** which CID/MID your unit reports. Read it with opcode 0x10 (§4.3), because it decides the DPI encoding (§5.2).

> Note: `filter-4e8J6azG.js` also contains "VXE R1 SE+" entries (PIDs 0x12DC and 0x1368, usage page **0xFF05**, `isNearlink`).
> Those belong to a different controller family (`solutionProvider: BITMOUSE`) and are **not** used for 0x1085.

### 1.3 Feature gating for CID/MID 2,31 (what the UI would show)
`rs.getMouseCidMid` (L2640-2655) merges the matching `CompxFiltersCustomMap` entry into `this.custom`, including `deviceFeatures`.
The renderer (`useDevice-DQmTSTNT.js`, split copy) then decides per feature. Features are either **opt-out** (shown unless
the entry says `false`) or **opt-in** (shown only if the entry says `true`). For `2,31` the entry says nothing, so:

| Feature key | Default | Result for 2,31 | Evidence (`useDevice` split copy) |
|---|---|---|---|
| `DpiRgb` | opt-out | **shown** (DPI lighting page) | `MQe` L94923: `!isEvision && deviceFeatures[DpiRgb] !== false`; used L96006, L96052 |
| `FarDistance` | opt-out (`?? true`) | **toggle shown**, backed by dongle-side opcodes `0x16/0x17` | L100876, L100894 |
| `MouseBhop` | opt-out, **and** needs `bhop` key in `mouseConfig` | **hidden** (see §5.1) | `FQe` L94952; `getMouseFunction` L2856 |
| `SensorAngle` | needs `mouseConfig.sensorAngle` **and** firmware >= remote `mouse-upgrade.json` value | **unknown** (remote data, no local entry for 2,31) | `OQe` L94930, `UQe` L94971 |
| `DpiToggle` | opt-in (compx) | **hidden** | L94915 (`supportDpiToggle`) |
| `FastTrigger` | opt-in | **hidden** | L94910 |
| `KeyDebounceDelay` | opt-out | shown | L94906 |
| `ScrollReverse` | needs `mouseConfig.scrollReverse` | **hidden** (compx never fills it) | L100879 |
| `DecorationLight`, `LogoLight`, `SideLight`, `FrontLight`, `LedZone`, `SliderControl` | opt-in | **hidden** | L94930 (`PQe`); `rs`-level L3796-3798 |
| `BottomButton` | opt-out | shown (slot 5 = DPI button) | L97201 |
| `TurnAround` | firmware bit (`GetMouseVersion` byte 7 bit0) | firmware dependent; UI bind button is hard-disabled (`je = we(()=>!1)`, L97372) | `Qe` chain L97360-97380 |
| `AthleticsMax` | remote `cordedMode` version | unknown (remote) | `W` L98419 |
| `XyDpi` | sensor in {3395, 3395Ultra, 3950*, 3955} | **false** for PAW3395SE (X/Y locked together in the UI) | `getMouseFeatureSupport` L2596 |
| `Fps13K`, `FrameSync`, `Lod26`, `SensorCenterPoint*`, `DynamicSensitivity` | opt-in / other controllers | not applicable | |

The 1K dongle limits the polling options to 125/250/500/1000 Hz (`H0e`, L98249; 2K/4K/8K lists are added only for the matching
`connectType`). Dongle-LED opcodes `0x14/0x15/0x18/0x19` apply only when `noDongleRGB` is false, which defaults to true for 1K
dongles (`LQe`, L94926), so they are **out of scope** for this device.

---

## 2. Transport

### 2.1 Report IDs, lengths and transfer type
From `es.transferForResult` / `R.promiseRun`:

```js
// es (filter-BBP-ukXM.js ~L2422)
async transferForResult(e,t){ return e.raw = await this.transferForResultAsync(e.toUint8Array(), 8, {deadline:t}), ... }
async transferForResultAsync(e,t,s){ const a=e[0]; return await this.promiseRun(a,e,t,s) }   // requestCode = byte0 = opcode
// R.promiseRun (base-hid-device-CX2GtNyE.js)
if (n /*feature*/) await this.device.sendFeatureReport(i,t);
else               await this.device.sendReport(i,t);      // feature defaults to false
```

| Item | Value |
|---|---|
| Host→device | **Output report, Report ID `0x08`**, sent with `HIDDevice.sendReport(8, data)` (interrupt OUT or SET_REPORT(Output), whichever the OS picks). **Feature reports are not used** by this controller. |
| Payload length (excluding report ID) | **16 bytes** (`Ge.SIZE = 16`) |
| On Linux hidraw | `write()` 17 bytes: `[0x08, b0..b15]` |
| Device→host | Input report. The controller reads `e.data` (report ID already stripped) and matches **byte 0 against the request opcode**. |
| Input report ID | **CONFIRMED on hardware (atk-hub-probe, 2026-12-19): `0x08`.** The hidraw `read()` returns 17 bytes, `[0x08, b0..b15]`. The bundle never checks it. |
| Input payload length | **CONFIRMED: 16 bytes.** The descriptor of interface `input1` declares report 8 as input 16 B / output 16 B, inside vendor collection **`0xFF02/0x02`**. The `0xFF04/0x02` collection that the WebHID filter matches is a sibling collection on the same interface and holds only feature report 6 (7 B). |
| Timeout / retries | `es.TIMEOUT_MS = 3000` ms per try, `MAX_RETRIES = 3`. GetWirelessMouseOnline uses a 300 ms deadline. After the retries fail, the app fabricates a 64-byte DataView with byte2=0xFF. |
| Unsolicited reports | byte0 = `0x00`: ignored (`onDeviceToHostReportReceived` is a no-op). byte0 = `0x0A`: ReportMouseStatus (§4.10). byte0 = `0x5B`/`0x5A`: upgrade status. |

### 2.2 Packet layout (`Ge` base class, all commands)

| Offset | Size | Field | Notes |
|---|---|---|---|
| 0 | 1 | `commandId` | opcode (§3), echoed in the reply |
| 1 | 1 | `commandStatus` | reply only: 0 = Success, 1 = Fail, 2 = EEPROMError, 0xFF = NotSupport (`Ae`) |
| 2–3 | 2 | `eepromAddress` | **big-endian** u16 (`DataView.setUint16(2, v)`, no little-endian flag) |
| 4 | 1 | `dataValidLen` | number of payload bytes used |
| 5–14 | 10 | payload | `baseOffset = 5` |
| 15 | 1 | `checkSum` | see §2.3 |

### 2.3 Packet checksum (exact code)
```js
// Ge.toUint8Array()  (filter-BBP-ukXM.js ~L1247)
toUint8Array(){
  const e=new Uint8Array(this.raw.buffer);
  return this.checkSum = 85 - (255 & (0,Ne.sum)([8, ...e.slice(0,15)])), new Uint8Array(this.raw.buffer)
}
```
`Ne` is lodash, and `checkSum` writes through `DataView.setUint8`, which wraps modulo 256. The report ID `0x08` is part of the sum:

```
byte[15] = (0x55 - ((0x08 + byte[0] + ... + byte[14]) & 0xFF)) & 0xFF
```
Equivalently, `(0x08 + sum(byte[0..15])) & 0xFF == 0x55`.
Replies use the **same convention**: `(0x08 + Σ reply b0..b15) & 0xFF == 0x55`. Observed on the dongle-answered replies to `0x03` and `0x1D`
(2 samples, atk-hub-probe). The app itself never validates incoming checksums.

Observed with the mouse **off**: the dongle answers `0x03` itself (status 0, mouseStatus 0) and `0x1D` (status 1 = Fail).
Mouse-side requests (`0x04`, `0x0E`, `0x10`, `0x12`, `0x08`) get **no reply at all** rather than an error status.

### 2.4 Per-field "CRC" inside EEPROM payloads
Most EEPROM values are stored as a pair `[value, crc]` with `crc = (0x55 - value) & 0xFF`.
Multi-byte groups use `crc = (0x55 - (v0+v1+v2...)) & 0xFF`. The app uses this to check values it reads back:
```js
isEepromCrcValid(e,t){ return t===(85-e&255) }
```

---

## 3. Opcodes (`Pe` enum, verbatim)

| Hex | Dec | Name |
|---|---|---|
| 0x01 | 1 | DownLoadData (used as "get mouse info / connection type") |
| 0x02 | 2 | DownLoadDriverStatus |
| 0x03 | 3 | GetWirelessMouseOnline |
| 0x04 | 4 | GetBatteryLevel |
| 0x05 | 5 | SetWirelessDonglePair |
| 0x06 | 6 | GetWirelessDonglePairResult |
| 0x07 | 7 | **SetEEPROM** |
| 0x08 | 8 | **GetEEPROM** |
| 0x09 | 9 | RestoreFactory |
| 0x0A | 10 | ReportMouseStatus (device→host) |
| 0x0B / 0x0C | 11/12 | Reserved1 / Reserved2 |
| 0x0D | 13 | EnterUSBUpgradeMode |
| 0x0E | 14 | GetCurrentConfig (onboard profile) |
| 0x0F | 15 | SetCurrentConfig (onboard profile) |
| 0x10 | 16 | GetMouseCIDMID |
| 0x11 | 17 | Reserved3 |
| 0x12 | 18 | GetMouseVersion |
| 0x13 | 19 | DongleExitPair |
| 0x14 / 0x15 | 20/21 | Set4KRGBMode / Get4KRGBMode (dongle LED) |
| 0x16 / 0x17 | 22/23 | SetFarDistanceMode / GetFarDistanceMode |
| 0x18 / 0x19 | 24/25 | SetDongleLightMode / GetDongleLightMode |
| 0x1D | 29 | GetDongleVersion |
| 0x5A | 90 | ReportMouseUpgradeErrorStatus |
| 0x5B | 91 | ReportMouseUpgradeStatus |

Most settings are read with **GetEEPROM 0x08** and written with **SetEEPROM 0x07**. Request: `[op, 0, addrHi, addrLo, len, payload…, cks]`.
The reply payload starts at byte 5.

---

## 4. Non-EEPROM commands

### 4.1 Battery: GetBatteryLevel `0x04` (class `Xe`)
Request: `04 00 00 00 00 …0… cks`. Reply:

| Offset | Field |
|---|---|
| 5 | `batteryLevel`: shown as `power`. The UI treats it as a percentage (`power:100` default). **UNCONFIRMED:** that the raw unit is exactly %. |
| 6 | `batteryCharge`: shown as `battery`, a charging flag (default 1). **UNCONFIRMED:** exact semantics (0/1). |
| 7–8 | `batteryVoltage`, u16 **big-endian** (unit **UNCONFIRMED**, probably mV) |

### 4.2 Mouse info / connection type: DownLoadData `0x01` (class `et`)
Request: `dataValidLen=8`, bytes 5..8 = 4 random bytes ("encryptedData").
Reply: byte 9 = cid, byte 10 = mid, byte 11 = `deviceType` (connect type enum: 0 dongle1K, 1 dongle4K, 2 wired1K, 3 wired8K,
4 dongle2K, 5 dongle8K, 6 wired2K, 7 wired4K, 8 nearlink). **UNCONFIRMED:** whether the firmware validates the random bytes.

### 4.3 CID/MID: GetMouseCIDMID `0x10` (class `ze`)
Reply: byte 5 = cid, byte 6 = mid, bytes 11..14 = uniqueId (shown as hex `aa.bb.cc.dd`).

### 4.4 Firmware versions
- GetMouseVersion `0x12` (`je`): version string = `hex(byte5) + "." + hex(byte6).padStart(2,"0")`. Byte 7 holds feature flags,
  where bit0 means TurnAround and FPS13K are supported (only when status==0).
- GetDongleVersion `0x1D` (`Je`): same format at bytes 5..6.

### 4.5 Wireless link: GetWirelessMouseOnline `0x03` (`Ft`)
Reply: byte 5 = mouseStatus (1 = online), bytes 6, 7, 8 = rfId3, rfId2, rfId1.

### 4.6 Onboard profile: GetCurrentConfig `0x0E` / SetCurrentConfig `0x0F` (`Ye`)
- Get: reply byte 5 = current profile index.
- Set: `dataValidLen=1`, byte 5 = profile index. **There is no `[value,crc]` pair here.**
- **UNCONFIRMED:** the index base (0 or 1) and the number of profiles. The controller has no bounds check.

### 4.7 Far-distance mode `0x16`/`0x17` (`Ze`)
byte 5 = mode, and set uses `dataValidLen=10`. Every R1 SE+ entry except the CORE26K ones disables this feature.

### 4.8 Restore factory `0x09`: empty payload. **Write operation, do not use in a read-only CLI.**

### 4.9 Pairing `0x05` / `0x06`
- `0x05`: bytes 5..6 = cid, mid, with `dataValidLen=2`.
- `0x06` reply: byte 5 = pairStatus, byte 6 = seconds left.

### 4.10 Unsolicited ReportMouseStatus `0x0A` (`Qe`)
Byte 5 is a bitmask of what changed on the device side:
`0x01` dpi, `0x02` report rate, `0x04` onboard profile, `0x08` DPI indicator light, `0x10` logo light, `0x20` lamp, `0x40` battery level.
After this report the app re-reads the changed values with the normal Get commands.

---

## 5. EEPROM map and value encodings (`Re.Address`)

### 5.1 Polling rate, DPI stage count, active DPI, bhop, button mode: address `0x0000`, len 10 (`tt`)

| Payload byte (abs. offset) | Field | Encoding |
|---|---|---|
| 5 | reportRate | `0x01`=1000 Hz, `0x02`=500, `0x04`=250, `0x08`=125, `0x10`=2000, `0x20`=4000, `0x40`=8000 |
| 6 | crc | `0x55 - v` |
| 7 | maxDpi (`dpiTotal`) | number of enabled DPI stages (§5.2 has 8 slots). **UNCONFIRMED:** exact semantics, inferred from the UI name `dpiTotal`. |
| 8 | crc | |
| 9 | currentDpi (`dpiLevel`) | active DPI stage index. **UNCONFIRMED:** 0- or 1-based. |
| 10 | crc | |
| 11 | bhop | `time_ms / 10`. The app ignores it for mid 26 and only uses it when cid==1 or a firmware version check passes. |
| 12 | crc | |
| 13 | buttonOperationMode | bit7 = DPI toggle enabled, bit0 = fast-trigger left, bit1 = fast-trigger right |
| 14 | crc | |

Write: SetEEPROM, addr 0x0000, len 10, and every pair is rewritten together.

**Audit additions (2,31).**
- *bhop is not exposed for 2,31.* `rs.getMouseFunction` (L2822-2870) reads `bhop` into `mouseConfig` only if
  `(isEepromCrcValid(bhop) && cid === 1) || isSupportUpgradeFeature("bhop")`, and never when `mid === 26`. `isSupportUpgradeFeature`
  (L3232) looks the `"cid,mid"` key up in the controller's `upgradeVersionMap`, which holds **only `2,134` and `2,135`** (`bhop: "1.00"`, L2566).
  For `2,31` (cid 2) both branches are false, so `mouseConfig.bhop` is absent and the bhop page is hidden (`FQe` L94952 needs the key).
  The byte exists and is CRC-valid on the live unit (raw 0 -> 0 ms), but ATK HUB never writes it for this model. **Do not add a bhop write.**
- *Setter shape.* `tt.create` (L1480-1488) writes `bhop = enable ? time/10 : 0` only when `t.bhop` is an object; the same call rewrites the whole block.
- *DPI-toggle and fast-trigger bits* of byte 13 (`buttonOperationMode`: bit7 / bit0 / bit1) are gated off for 2,31 (opt-in features, §1.3). Preserve them on every block write.
- *Report-rate options on the 1K dongle:* codes `0x01, 0x02, 0x04, 0x08` only (H0e, L98249). Codes `0x10/0x20/0x40` need 2K/4K/8K `connectType`.

### 5.2 DPI stage values: addresses `0x000C`, `0x0014`, `0x001C`, `0x0024`, len 8 each (`it`)
Each read returns **2 stages**: stage *k* sits at payload byte `5 + 4*(k%2)`, packed as `[xDpi, yDpi, dpiEx, crc]`
with `crc = (0x55 - (x+y+ex)) & 0xFF`. Addresses: dpi1=12, dpi3=20, dpi5=28, dpi7=36. Stages 1–8 → `[12:0, 12:1, 20:0, 20:1, …]`.

The way the raw bytes turn into DPI **depends on the sensor**, which comes from CID/MID (§1.2). The function is `he(x,y,ex,sensor)`:

**PAW3395SE** (CID/MID 2,31 / 2,32 / 2,116 / 2,130) uses function `le()` and a lookup table:
```js
function le(e,t,s){
  const a={xDpiValue:18e3,yDpiValue:18e3},
        r=s.toString(2).padStart(8,"0").split("").map(Number),
        i=pe.find(t=>t.hex===e), o=pe.find(e=>e.hex===t);
  return i&&(a.xDpiValue=r[6]?i.double:i.target), o&&(a.yDpiValue=r[2]?o.double:o.target), a
}
```
- `r[6]` is dpiEx bit **0x02**, the "doubled" flag for X. `r[2]` is dpiEx bit **0x20**, the same flag for Y.
- An X or Y byte missing from the table decodes to 18000.
- The full 200-entry table `pe` (raw byte → DPI, plus the doubled value) is extracted verbatim to
  [`PAW3395SE_DPI_TABLE.csv`](core/data/PAW3395SE_DPI_TABLE.csv). The mapping is non-linear: raw bytes 7, 13, … are skipped.

**CORE26K** (CID/MID 2,136 / 2,137):
```js
xDpiValue:(1+(e|(12&r)>>2<<8))*(2&r?100:50)*(1&r?2:1),
yDpiValue:(1+(t|(192&r)>>6<<8))*(32&r?100:50)*(16&r?2:1)
```
That is: X = `(1 + (x | ((ex>>2)&3)<<8)) * (ex&0x02 ? 100 : 50) * (ex&0x01 ? 2 : 1)`. Y uses bits `0xC0` (high), `0x20` (step) and `0x10` (×2).

**PAW3950Ultra** (the fallback before CID/MID is known) is also in `he()`, but it does not apply to any R1 SE+ entry.

### 5.3 DPI colours: `0x002C`, `0x0034`, `0x003C`, `0x0044`, len 8 (`nt`)
These use the same 2-per-read layout as §5.2, packed as `[r, g, b, crc]`.

### 5.4 Debounce, Motion Sync, sleep, angle snapping, ripple: address `0x00A9` (169), len 10 (`dt`)

| Byte | Field | UI key | Encoding |
|---|---|---|---|
| 5 | stabilizationTime | `keyDebounceTime` | raw value = **milliseconds** (analytics label `debounceTimeMs`) |
| 6 | crc | | |
| 7 | motionSync | `moveSync` | 0 = off, 1 = on (the app writes the UI value 0/1) |
| 8 | crc | | |
| 9 | closeLedTime | `sleepTime` | raw = `sleepTime / 10`, and the getter multiplies by 10. **UNCONFIRMED:** the unit of the UI value (seconds vs. other). |
| 10 | crc | | |
| 11 | linearCorrection | `lineCorrection` | 0/1. The UI string is "Straight Line Correction", i.e. **Angle Snapping** (inferred from naming). |
| 12 | crc | | |
| 13 | rippleControl | `rippleCorrection` | 0/1 ("Ripple Correction") |
| 14 | crc | | |

Writes to any of these five settings rewrite the whole 10-byte block (`setMouseFunction`).

**Audit additions (2,31).**
- *Sleep unit is seconds.* The only UI control (`SensorPowerTime`, `useDevice` L101058, options `i8e` L100207) offers
  `30 s, 1 min, 2 min, 3 min, 5 min, 20 min, 25 min, 30 min` = UI values `30, 60, 120, 180, 300, 1200, 1500, 1800`, i.e. raw `3, 6, 12, 18, 30, 120, 150, 180`.
  The live unit holds raw `6` = 60 s, which is one of those options. Max raw is 180, so it always fits one byte.
- *Debounce options* (`DebounceDelay`, `a8e` L100181): `0, 1, 2, 4, 8, 15, 20` ms. The `0 ms` entry is removed only when the model sets `noZeroKeyDebounce`
  (the bundle's 2,31 entry does not, so 0 ms is offered). Values below 4 ms trigger a confirmation dialog in the app.
- *Motion sync / angle snapping / ripple* are the three toggles of `GeneralConfig` (`s3e`, L100880-100911; keys `moveSync`, `lineCorrection`,
  `rippleCorrection`). The UI label of `lineCorrection` is `mouseFunction.straightLineCorrection`, so the "angle snapping = linearCorrection" inference stands.
  Each toggle calls `setMouseMoveSync / setMouseLineCorrection / setMouseRippleCorrection`, which all route to `setMouseFunction` -> `dt.create` (whole-block write).

### 5.5 Sensor performance / sensor sleep: address `0x00B5` (181), len 6 (`gt`)
Byte 5 = sensorSleepEnabled, byte 7 = sensorSleepTime/10, byte 9 = sensorModel
(0 Base, 1 Athletics, 2 AthleticsMax, 3 AthleticsMax13K, 4 FrameSync). Each value is followed by its crc byte.
`setMouseSleepTime` writes the same value to §5.4 byte 9 and to byte 7 here (with enabled=1).

**Audit additions (2,31).** `rs.setMouseSleepTime` (L2961-2970) = `setMouseFunction({...cfg, sensorSleepTime: sleepTime, sensorSleepEnabled: 1})`
followed by `setMousePerformance(...)` (`gt.create`, L1700), which writes `sensorSleepEnabled`, `sensorSleepTime/10` and the **UI-held** `sensorModel`.
There is no UI control that writes `sensorSleepEnabled = 0`; `sensorSleepEnabled` is therefore not an independent setting, it is switched on as a side effect of choosing a sleep time.
The live unit reads `enabled = 0, time raw 6, model 0`, i.e. it has never been touched by ATK HUB. Enabling it from here must replicate the exact two-block write (core's `SetSleep` already does).
`sensorModel` choices offered for a compx mouse (`$`, L98440): `0 Base` ("basic mode") and `1 Athletics` ("competitive firmware"). `AthleticsMax` (2 / 3) is offered
only if remote `mouse-upgrade.json` gives a `cordedMode` version for the model (`W`, L98419); there is **no local `2,31` entry**, so treat 2/3 as unavailable and refuse them.

### 5.6 LOD ("silentHeight"): address `0x000A` (10), len 2 (`st`)
Byte 5 = silentHeight, byte 6 = crc. Value map, taken from the analytics layer (`R2e`, `useDevice-DQmTSTNT.js`) and shared by all mouse controllers:
`1 → 1 mm`, `2 → 2 mm`, `3 → 0.7 mm`. The UI label is "LOD Height Tolerance". **Audit result:** `SilenceHeight` (`useDevice` L101098-101150, list `y`) offers `1 mm (1)` and `2 mm (2)` for every sensor except PAW3950 / PAW3950DM, which add `0.7 mm (3)`.
The R1 SE+ is PAW3395SE, so **raw 3 is not a value ATK HUB ever writes for 2,31**. Raw 3 is not documented as safe: keep it read-only/decoded and drop it from the panel's writable list.

### 5.7 Sensor angle (angle tuning, not snapping): address `0x00BD` (189), len 4 (`yt`)
Byte 5 = angle, byte 7 = angleSwitch (each followed by crc). **UNCONFIRMED:** the signed or unsigned encoding of the angle.
CORE26K R1 SE+ entries disable this feature.

### 5.8 Other addresses seen (not needed for v1)
rollingDelay `0x00E3` (len 2), fastTriggerDebounce `0x1B4C`, sensorCenterPoint `0x1B48`/`0x1B50`, and keyShortcuts `0x0100 + 32*n` (§6.3).
**Address enum, decimal -> hex** (`Re.Address`, L932): `fastTriggerDebounce = 6988 = 0x1B4C`, `sensorCenterPoint = 6984 = 0x1B48`, `sensorCenterPointV2 = 6992 = 0x1B50`,
`dynamicSensitivity = 6960 = 0x1B30`, `rollingDelay = 227 = 0xE3`, `angle = 189 = 0xBD`, `rfTxTime = 187 = 0xBB` (written by nothing found), `moveCloseLights = 179 = 0xB3` (no reader/writer found), `decorationLight = 160 = 0xA0`, `macroN = 0x300 + 0x180*N`.

### 5.9 DPI indicator lighting, `0x004C` len 8 (`ut` in `filter-BBP-ukXM.js`; address enum `Re.Address.dpiRGBLightingEffects = 76`)

Shown for 2,31 (§1.3). **Frame format verified from the ATK HUB bundle** (getters/setters and `create`, not guessed). Data bytes are four `[value, 0x55 - value]` pairs, so the block is 8 bytes with no padding or reserved byte:

| Data byte (abs. payload offset) | Field | Encoding (ATK HUB maps) |
|---|---|---|
| 0 (5) | mode | `1` steady (`Sürekli Açık`), `2` breathing (`Nefes Alma`) |
| 1 (6) | crc | `0x55 - mode` |
| 2 (7) | brightness | `16` low, `128` medium, `255` high |
| 3 (8) | crc | `0x55 - brightness` |
| 4 (9) | speed | `1` slow, `3` medium, `5` fast |
| 5 (10) | crc | `0x55 - speed` |
| 6 (11) | enabled (`dpiRGBEnabled`) | `0` off (`Kapat`), `1` on |
| 7 (12) | crc | `0x55 - enabled` |

Write = SetEEPROM `0x07`, addr `00 4C`, len 8, as above. ATK HUB's `create` writes `enabled = 0` for "Off" and **does not set the mode pair** (it stays `00 00` in its zero-initialised buffer), then always rewrites brightness and speed. So after ATK HUB's own "Off" the block reads `00 00 <b> <crc> <s> <crc> 00 55`.

**What atk-hub-linux does (`SetDpiLight`, read-modify-write):**
- reads the live 8 bytes first (a full refresh now includes `GetEEPROM 0x004C len 8`);
- `Kapat` changes only the enabled pair (`00 55`); mode, brightness and speed stay byte-for-byte as read (it does not copy ATK HUB's `00 00` mode);
- `Sürekli Açık` / `Nefes Alma` change the mode pair (`01 54` / `02 53`) and set enabled to `01 54`;
- refuses to write unless the block is a verified baseline: every pair's check byte right, brightness in {16,128,255}, speed in {1,3,5}, enabled in {0,1}, mode in {1,2} (or `00 00` while disabled, ATK HUB's own off state). An erased (`FF`) or otherwise unknown block is shown but locked;
- the same validation runs in `WriteFrame::set_eeprom`; the block is read back and compared byte for byte (the standard write engine).
- Brightness and speed are not user-selectable in the panel; they are preserved as read.

Read-only check of the real mouse (sends only `GetWirelessMouseOnline` and `GetEEPROM 0x004C len 8`):
`atk-hub-probe --read-dpi-light`.

**Still UNCONFIRMED on hardware (no live frame captured yet):** the bytes the R1 SE+ actually returns at `0x004C` (a never-written unit may read `FF`); whether a unit without a physical DPI LED honours or ignores the write; whether the mouse also pushes a `0x0A` report with flag `0x08` after a write; and whether `0x004C` is stored per onboard profile (assumed, like the other EEPROM blocks, §8b).

---

## 6. Button remapping

### 6.1 Key slots
6 buttons are read with GetEEPROM len 8, **2 buttons per read**, from addresses `key0=0x60`, `key2=0x68`, `key4=0x70`:

| UI button | address | default `[class, v1, v2]` |
|---|---|---|
| left    | 0x60 (+0) | `[1,1,0]` |
| right   | 0x64 (+4) | `[1,2,0]` |
| center  | 0x68      | `[1,4,0]` |
| side1   | 0x6C      | `[1,8,0]` |
| side2   | 0x70      | `[1,16,0]` |
| bottom  | 0x74      | `[2,1,0]` (DPI cycle) |

Each slot is 4 bytes, `[keyClass, value1, value2, crc]` with `crc = (0x55 - (c+v1+v2)) & 0xFF` (`Te.createDataView`).
A write is SetEEPROM to the slot address with len 4.

### 6.2 `keyClass` (`Re.ButtonKeyClass`)
0 Close/disabled, 1 Mouse, 2 Dpi, 3 RollSideToSide (horizontal scroll), 4 FirepowerKey (v1=interval, v2=count), 5 ShortcutKey,
6 Macro (v1=macroId, v2=mode: 0xFE stop-immediately, 0xFD repeat-until-next-press, 0xFF repeat-until-any-press, otherwise a loop count),
7 ReportRate, 8 Chandeliers, 9 ConfigFile (profile switch, v1 = **UNCONFIRMED**), 10 DpiLock, 11 Wheel (1 up / 2 down), 12 TurnAround.

- Mouse v1: 0 disable, 1 L, 2 R, 4 M, 8 Back, 16 Forward.
- Dpi v1: 1 cycle, 2 plus, 3 minus.

### 6.3 Keyboard shortcuts (class 5), fully decoded in the 2026-12-21 audit

**Slot value.** The button slot for a shortcut is `[5, 0, 0, crc]` (`Fe.create`, `crc = 0x55 - 5 = 0x50`): the slot does **not** say where the shortcut lives.
The area is implied by the **physical button position** `n` (0..5, the same order as §6.1): `area(n) = 0x0100 + 0x20*n`
(`Re.Address.keyShortcuts0..5` = 256, 288, 320, 352, 384, 416; entries up to `keyShortcuts15` = 736 exist in the enum but only 0..5 are used for compx).
`n` is found by looking the button's *default* tuple up in `buttonKeysValue` (`setShortcutAction` L2725-2740).

**Area layout** (`ct` packet, L1742; written/read 10 bytes at a time, `dataValidLen = 10`):

| Address | Payload byte 0 | Payload bytes 1..9 |
|---|---|---|
| `area` | `count` (number of events, 1..6) | event bytes 0..8 |
| `area + 10` | event bytes 9..18 | |

Event bytes are `count` consecutive 3-byte events `[status|type, value1, value2]` followed by **one checksum byte**:
`cks = (0x55 - (count + sum(all event bytes))) & 0xFF`. Total event data = `3*count + 1` bytes, so with `count = 6` it is 19 bytes (exactly fills 9 + 10).
The second write is sent only when `3*count + 1 > 9` (`count >= 3`); for `count <= 2` one write suffices. Unused payload bytes are zero.
Reader (`_getShortcutAction`, L3399): reads both 10-byte chunks, treats `count == 0` or `count > 6` as "no shortcut", and does **not** validate the checksum.

**Event byte 0** (`Le`, L1136): bit7 = key **down**, bit6 = key **up**, neither = scroll; bits 2..0 = type
(`000` modifier, `001` general key, `010` media, `011` power, `100` mouse, `101` move-XY, `110` scroll; the three-byte shortcut event only defines 000..100).
`Le.keyType` is given as a *string*, e.g. `"001"`; `e.toString(2)` on that string is a no-op, which is why the UI passes strings.

**What the UI emits for a compx mouse** (`useDevice` `Qe`, L97423-97428; `Zz` L28451): input is `[mainKeyUsage, ...modifierUsages]`, with modifier usages 224..231.
For `[K, M1, M2]` it writes the sequence **all downs first, then all ups**, modifiers in the order given:

```
["000",Down,mask(M1),0] ["000",Down,mask(M2),0] ["001",Down,K,0]   ["000",Up,mask(M1),0] ["000",Up,mask(M2),0] ["001",Up,K,0]
```
with `mask(224..231) = 0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80` (LCtrl, LShift, LAlt, LGui, RCtrl, RShift, RAlt, RGui) in `value1`; `value2 = 0`.
A key without modifiers is just `[Down K] [Up K]` (count 2, one write). With `2*(M+1) <= 6` events, **at most 2 modifiers + 1 key** fit (limit comes from the reader's `count <= 6` check, not from a writer check).
`K` is a standard HID keyboard usage (`keyboard.code-map-B2gNuznn.js`: `KEY_A = 4`, ... `KEY_ENTER = 40`, `KEY_ESC = 41`, ...), value1 is one byte.
`status` byte examples: modifier down `0x80`, modifier up `0x40`, key down `0x81`, key up `0x41`.

**Write sequence for "assign shortcut to button n"** (`handleUpdateShortcuts`, L96919-96925):
1. `setShortcutAction`: write `area(n)` (and `area(n)+10` if `count >= 3`).
2. `setKey` with `[5, 0, 0]`: SetEEPROM `0x60 + 4*n`, len 4, `[5, 0, 0, 0x50]`.
Order matters for safety: the slot must be switched to class 5 only after the area is valid. Reverting = write the default slot tuple (§6.1) back; the area may stay.

**Media keys, system actions.** Class 5 on a 2,31 only ever carries modifier and general-key events from the UI. There is **no standalone media or system key class** in `ButtonKeyClass` (§6.2).
Media (`010`), power (`011`), mouse (`100`) and scroll (`110`) events exist **only inside macros** (§6.4). The UI media table (`keyboard.code-map-B2gNuznn.js`) uses consumer usages
`0xB5 next, 0xB6 prev, 0xB7 stop, 0xCD play/pause, 0xE2 mute, 0xE9 vol+, 0xEA vol-, 0x6F/0x70 brightness+/-` plus codes > 255 (`0x183 player, 0x18A mail, 0x192 calculator, 0x194 my computer, 0x221 search, 0x223..0x227 web, 0x22A favourites`).
The macro writer stores `value1 = keyCode` in **one byte** and `value2 = 0` (L3036-3060), so codes > 255 would be truncated. How the firmware encodes them is **UNCONFIRMED** (needs a capture).

### 6.4 Macros, fully decoded in the 2026-12-21 audit

**Memory.** 12 macro slots are read/written (`macro0..macro11`, `getMacro` L2988, `setMacro` L3026); the enum has 16: `0x0300 + 0x180*i` (768, 1152, 1536, ..., 6528). Each slot is **384 bytes**.
`_resetMacro` (L3427) re-initialises **all 16** slots; `resetDevice` calls `RestoreFactory 0x09` and then `_resetMacro`.

**Slot layout** (offsets from `base`):

| Offset | Size | Content |
|---|---|---|
| 0 | 1 | `0x08` (header constant; meaning **UNCONFIRMED**, always written as 8) |
| 1..8 | 8 | `0x02` x 8 (constant; meaning UNCONFIRMED) |
| 9..30 | 22 | `0xFF` x 22 (constant padding) |
| 31 | 1 | `count` = number of events (reader rejects `0` or `> 70`) |
| 32 .. 32+5*count-1 | 5*count | events, 5 bytes each |
| 32+5*count | 1 | `cks = (0x55 - (count + sum(event bytes))) & 0xFF` |

Max `31 + 1 + 5*70 + 1 = 383 <= 384`. The whole `[header(31), count, events, cks]` buffer is written in **10-byte SetEEPROM chunks** at `base + 10*k` (`dataValidLen = 10`, last chunk zero-padded),
so a write of `N` events issues `ceil((33 + 5*N)/10)` frames. Reads: `GetEEPROM base+31 len 1` for the count, then `GetEEPROM base+32+10*k len 10` (two events each, `ht.get`).
(Reader bug to avoid: it loops `5*count/10` times, so an odd `count` yields a trailing garbage event; use `ceil`.)

**Event** (`_e`, L1196): `[status|type, value1, value2, delay_hi, delay_lo]`, delay big-endian u16 in ms.
`status` as in §6.3 (`0x80` down, `0x40` up, `0x00` scroll); type `000` modifier (value1 = bitmask as in §6.3), `001` key (HID usage), `010` media, `011` power, `100` mouse (value1 = `1 L, 2 R, 4 M, 8 Back, 16 Fwd`), `110` scroll.
Scroll events are emitted **as a pair** per UI action: `[scroll|110, 0x01 (up) or 0xFF (down), 0, delay]` then `[scroll|110, 0x00, 0, delay]` (L3047-3050); the reader decodes `value1 > 127` as negative.
Delay rule (L3036): `F(sensor)` is `0` for every sensor (its backing map `d` is empty, `mouse-skins` `B`), so each delay is `max(0, delay || 1)`: a zero delay is written as 1 ms. Delays are `setUint16`, so values above 65535 wrap.
Event order is the user's order; no automatic key-up is generated (the UI emits explicit down/up events).

**Binding a macro to a button.** Order (`useDevice` L97392-97400): (1) `setMacro(macroList, id)` writes slot `id`; (2) `setKey` with `[6, id, mode]` -> SetEEPROM `0x60 + 4*n`, `[6, id, mode, crc]`.
`id` is the **0-based slot index** (`macroList[e[1]]`). `mode` is the byte after translation (`setKey` L2718): UI "stop on release" `0 -> 0xFE`, "repeat until next press of this key" `1 -> 0xFD`, "repeat until any key" `2 -> 0xFF`,
and `3 + N -> N` (loop count N; UI range 1..255 in the other controllers, **UNCONFIRMED** for compx). The app refuses to bind an empty macro slot.
`macroType` map: `Re.ButtonKeyValue2Macro` = `StopImmediately 254, RepeatUntilNextKeyPress 253, RepeatUntilNextAnyKeyPress 255`. Trigger modes beyond these three (the `Press-and-execute-N-times...` family, values 4..) are enum members of other controllers only.

**Implementation in atk-hub-core (2026-12-21, after slot 0's header matched on a live R1 SE+ 2,31 fw 3.15).**
Full read: header (4 reads), count, then `ceil((5·count+1)/10)` reads of events + checksum. Write: the slot image is cut into 10-byte chunks at `base+10k`
(last chunk zero-padded but clamped to the 384-byte slot, so a 70-event macro never spills into the next slot), ordered **invalidate (count 0xFF) → all other chunks → count chunk last**,
every chunk verified by reading the same chunk back; an interrupted write leaves an empty slot, not a half-valid one. Writes are refused unless slot 0's header still equals `08 02×8 FF`.
Clear: one 10-byte chunk at `base+30` of `FF×10` (count byte 0xFF, how empty slots read on hardware). Bind: `[6, slot, mode]` only for a slot that reads back valid, never on the sole Left Click button.

> **Status:** macro writing is implemented and can be sent with `--enable-writes`. It is **experimental and unverified on real hardware**.
> Without the flag it stays a dry run.

**Writer risk list** (why this stays experimental until captured): 384-byte slots with 10-byte chunked writes are *not* atomic; a half-written macro bound to a button is a real failure mode; the header constants and the
macro-list <-> slot mapping are not independently verified; media codes > 255 are unresolved; the stored macro names/frequency live only in the PC's localStorage (`ATK_MACRO_META_*`), not on the mouse.

---

## 7. Mapping running apps/games to profiles

The feature is called "auto-onboard-switch" / "game link". It is **host-side only and Windows-only**.

1. The main process (`app/dist-electron/main/index.js`, class `M7`) runs `KR.SystemActivityMonitor`, which comes from the native module
   `atk-mouse-system-api.win32-x64-msvc.node`. The log message reads "Windows activity monitor". The monitor emits a `foreground` event whenever the
   focused window's executable changes.
2. `matchAppName(appPath)` strips `.exe`/`.app` from the path. It then checks each bound entry: the foreground path must
   contain the bound path's directory, and the regex `new RegExp(entry[0].name, "i")` must match the executable's base name.
   On a match, the main process sends IPC `game-detection-event` with `matchedConfig` to the renderer.
3. The renderer (`useDevice-DQmTSTNT.js`, `applyGameProfileNow` → `applySingleDeviceConfig`) looks up the stored
   per-device binding. It calls `controller.getProfile()` and, if the stored value differs, `controller.setProfile(index, true)`.
   For this controller that sends **SetCurrentConfig `0x0F`** with byte 5 = profile index (§4.6). When no app matches, the app
   falls back to the stored "default" binding the same way.
4. Bindings are stored in app storage (`S7e`, keyed by device id). Nothing is written to the mouse except the profile index.

A Linux re-implementation would watch the focused window itself (X11 `_NET_ACTIVE_WINDOW` or a compositor IPC) and send `0x0F`.

---

## 8. Read-only command set for a hidraw CLI

All of these are GetXxx or GetEEPROM. They write only the request packet and change no stored state.

| Purpose | Request bytes 0..4 (then zeros, then byte 15 = cks) |
|---|---|
| Battery | `04 00 00 00 00` |
| Online | `03 00 00 00 00` |
| CID/MID | `10 00 00 00 00` |
| Mouse FW | `12 00 00 00 00` |
| Dongle FW | `1D 00 00 00 00` |
| Profile | `0E 00 00 00 00` |
| Rate/DPI count/active | `08 00 00 00 0A` |
| LOD | `08 00 00 0A 02` |
| DPI stages 1–2 … 7–8 | `08 00 00 0C 08`, `08 00 00 14 08`, `08 00 00 1C 08`, `08 00 00 24 08` |
| Debounce/MS/sleep/angle snap/ripple | `08 00 00 A9 0A` |
| Sensor perf | `08 00 00 B5 06` |
| Angle | `08 00 00 BD 04` |
| Buttons | `08 00 00 60 08`, `08 00 00 68 08`, `08 00 00 70 08` |

Worked checksum example (Battery): sum = `0x08 + 0x04 = 0x0C`, so cks = `(0x55 - 0x0C) & 0xFF = 0x49`.
hidraw write: `08 04 00 00 00 00 00 00 00 00 00 00 00 00 00 00 49`.

## 8b. Write results confirmed on hardware (atk-hub-probe, 2026-12-19)

| Write | TX | Observed RX |
|---|---|---|
| SetCurrentConfig → 1 | `08 0F 00 00 00 01 01 00 … 00 3C` | **exact echo** `08 0F 00 00 00 01 01 00 … 00 3C`, then unsolicited `08 0A 00 00 00 0A 04 00 … 00 35` |
| SetCurrentConfig → 0 | `08 0F 00 00 00 01 00 00 … 00 3D` | exact echo, then the same `08 0A … 04 …` event |
| SetEEPROM 0x0000 (active stage 1→0) | `08 07 00 00 00 0A 01 54 04 51 00 55 00 55 00 55 93` | **exact echo** of the TX frame |

What these results confirm:
- **ACK format.** The ACK for both write opcodes is a byte-for-byte echo of the request. Status (byte 1) is 0x00, and the checksum convention is unchanged.
- **Unsolicited report after a profile switch.** The `0x0A` frame is ReportMouseStatus (§4.10). Byte 4 = `0x0A` is the length. Byte 5 = **`0x04`**, the "configFile changed" bit.
  This frame does not come after SetEEPROM 0x0000.
- **Read-back.** Read-back with GetCurrentConfig / GetEEPROM matched byte for byte. Values persist at least until the next read.
- **Profile index base and per-profile data.** The profile index is **0-based**, and profiles 0 and 1 exist. Each profile holds its own EEPROM block values. Profile 1 read
  `active_stage=3, debounce=4, motionSync=0, sleep raw=0x1E`, while profile 0 read `active_stage=1, debounce=8, motionSync=1, sleep raw=0x06`.
  After a profile switch, every EEPROM address read returns the **active** profile's data.
- **Active-stage index base.** `currentDpi` is the **0-based** active stage index: writing 0 selected the first stage (700/800 DPI).
- Still **UNCONFIRMED**: whether profiles 2 and 3 exist (4 assumed), and whether written values persist across a power cycle.

## 9. Summary of UNCONFIRMED items (updated 2026-12-21)
Resolved by the audit:
- ~~Unit of sleep time~~: seconds (§5.4). ~~Does 2,31 expose bhop~~: no (§5.1). ~~DpiRgb / FarDistance disabled for 2,31~~: not disabled (§1.2, §1.3). ~~Shortcut layout~~ (§6.3). ~~Macro layout~~ (§6.4). ~~Macro id base~~: 0-based (§6.4).
- ~~LOD raw 3 on R1 SE+~~: never written for PAW3395SE (§5.6).

Still open (each needs a **read-only** live capture or stays blocked):
- Which values of `0x004C` (DPI lighting) the live mouse returns, and whether a unit without a DPI LED honours writes (frame format itself is verified, §5.9; `atk-hub-probe --read-dpi-light` reads it).
- Whether the dongle answers `0x17` (GetFarDistanceMode) for a 2,31 behind a 1K dongle, and what byte 5 means. `0x17` is a Get opcode; `0x16` (Set) is not allowed until `0x17` is understood.
- `SensorAngle` (`0xBD`) and `AthleticsMax` visibility for 2,31 depend on a **remote** `mouse-upgrade.json`; no local data. Treat as unavailable.
- Media-key encoding for codes > 255, and the meaning of the macro slot header bytes (`08`, `02 x8`, `FF x22`).
- Loop-count range for macro mode `N`, and how the firmware treats a bound macro whose slot is empty.
- Power-cycle persistence of written values; number of onboard profiles (2 confirmed, 4 assumed); battery units; `0x01` DownLoadData "encrypted" bytes.
- That unsolicited `0x0A` flags 0x08 (DPI light), 0x10 (logo), 0x20 (lamp) are meaningful on 2,31 (only 0x04 was observed).

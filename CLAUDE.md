- Keep writes disabled unless `--enable-writes` is explicitly passed.
- Never remap the only Left Click slot until another slot is mapped to Left Click.
- Do not invent protocol opcodes; mark unverified bytes as UNCONFIRMED.
- Keep keyboard shortcuts, macros and other unconfirmed button classes read-only.
- Do not test other settings on hardware until both opcode tests pass.

Note: macro writing exists behind `--enable-writes`, but it is **experimental and unverified on real hardware**. The rules above still apply.

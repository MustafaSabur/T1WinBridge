# From T1Bridge

These files are unchanged copies from
[T1Bridge](https://github.com/standardagents/t1bridge), commit
`81cbdf81026a16e02f0bea74735c6b029a8ffae2`, under the MIT license in `LICENSE`.

Only what the Windows build needs is here: the protocol library, two readers for
the factory calibration, the anti-replay protocol, and the C code for the T1's
security chip with its tests. T1Bridge's Linux kernel drivers have other licenses
and are not included.

Do not edit these files. `engine/build.rs` and `engine/bridge/build.rs` make the
few changes Windows needs in temporary copies, and stop if the text they expect
is gone.
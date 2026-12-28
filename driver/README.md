# Driver package

**State: only the text file `T1WinBridge.inf` exists. It has not been signed,
installed or checked with Microsoft's own tools.**

T1WinBridge talks to three functions inside the T1 through Windows' own WinUSB
driver. Today `t1winbridge enroll` makes those links itself, because no package names them.
Windows drops such a choice whenever another WinUSB driver is installed. This
package names the three functions, so Windows keeps the links by itself.

| Function | Used for | Windows' choice without this package |
| --- | --- | --- |
| `MI_04` | Network link to the T1, control | `usbncm.inf`, does not start (code 10) |
| `MI_05` | Network link to the T1, data | None |
| `MI_07` | The T1's security chip | None |

- It has no code of its own. All three use `winusb.sys`, which is part of Windows.
- Only SYSTEM and administrators may open the three functions.
- The other T1 functions and the T1 as a whole keep Apple's and Microsoft's drivers. The
  Touch Bar's two functions, `MI_02` and `MI_03`, are not in it: in Boot Camp mode the
  same numbers belong to the keyboard and the light sensor.
- These functions exist only while the T1 is in its full USB mode, so the package
  does nothing until T1WinBridge switches the T1.

## Before a release

1. Check the text with `infverif /w` and make the catalog with `inf2cat`. Both are
   in the free Windows Driver Kit.
2. Sign it. The sure way is attestation signing: the package goes to Microsoft's
   Partner Center in a CAB file signed with an EV certificate, and comes back
   with Microsoft's signature. A package without code of its own may also install
   with an ordinary code signing certificate, after a question to the user. That
   is not confirmed yet for the current Windows 11.
3. Test on a Mac that never had the hand-made links, and on one that has them.
   Check first that `t1winbridge unlink` and an uninstall still leave the T1 as it
   was, because undoing the hand-made links was written without this package.
4. Test that another WinUSB driver, such as Apple's for an iPhone, no longer
   removes the links.

Real Windows Hello is a different matter. It needs a fingerprint driver with a
Windows Hello signature, which attestation signing does not give.

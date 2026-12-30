<img src="assets/icon.svg" width="96" alt="">

# T1WinBridge

T1WinBridge lets you sign in to Windows 11 and unlock it with
Touch ID on a T1 MacBook Pro running Boot Camp. The [Touch Bar](docs/Details.md#touch-bar)
still provides brightness, volume, media and function keys while Touch ID is active.

**17-second demo** · Unlocking Windows 11 with Touch ID and adjusting the
volume on a 2016 MacBook Pro.

https://github.com/user-attachments/assets/7a405611-16be-48bf-978a-06885243eea9

## Compatible Macs

| MacBook Pro with Touch Bar | Model identifier | Status |
| --- | --- | --- |
| 15-inch, 2016 | `MacBookPro13,3` | Tested |
| 13-inch, 2016 | `MacBookPro13,2` | Experimental |
| 13-inch, 2017 | `MacBookPro14,2` | Experimental |
| 15-inch, 2017 | `MacBookPro14,3` | Experimental |

On experimental models, Setup asks for confirmation before continuing.
Touch ID or the Touch Bar may stop working. Make sure you know your Windows password.
[Report a test result](https://github.com/MustafaSabur/T1WinBridge/issues/new?template=compatibility.yml)
to help verify compatibility. See the [testing guide](docs/Details.md#reports-from-other-macs).

## Requirements

- Windows 11 (64-bit) with Apple's Boot Camp drivers on a Mac listed above.
- Administrator access to install T1WinBridge and manage fingerprints.
- A Windows password for each account. A PIN alone is insufficient. Use a local
  account if possible. [Microsoft account sign-in](docs/Details.md#microsoft-accounts)
  remains unverified. In testing, a work account needed its password or PIN after
  a restart or shutdown.

## Good to know

T1WinBridge uses a custom Windows credential provider for sign-in and unlock. It
doesn't enable Windows Hello in apps or on websites. You can still sign in with
your password or PIN.

**Use a unique Windows password.** T1WinBridge stores an encrypted copy on the PC.
An administrator can recover it, as can someone with physical access to an
unencrypted disk. See [who can access your data](docs/Details.md#who-can-do-what).

## Install

Keep the [recovery guide](docs/Recovery.md) on another device.

1. Download `T1WinBridge-Setup-<version>.exe` from the
   [latest release](https://github.com/MustafaSabur/T1WinBridge/releases/latest).
   The installer is unsigned. Review the [Windows security settings](docs/Details.md#what-you-need)
   if Windows blocks it.
2. Run Setup, enroll a fingerprint and test it on the lock screen. Rest your finger
   lightly on the sensor. Pressing the power button puts the Mac to sleep.

**Upgrading from v0.3.2 or earlier?** That version appears in Windows as
**Fingerprint Sign-in for Boot Camp**. [Uninstall](#uninstall) it first and choose
**Shut down now** at the end. This removes everyone's saved fingerprints and passwords
from the app. Start Windows, install T1WinBridge and enroll again. If you saved the old
recovery guide, replace it with the [new one](docs/Recovery.md), because the folder and
file names have changed.

**Using macOS on the same Mac?** Enroll your fingerprint separately in Windows.
If T1WinBridge reports an existing fingerprint during initial enrollment, try a
[full shutdown](docs/Details.md#fingerprint-enrollment-and-macos) before changing any macOS settings.

## Manage accounts and fingerprints

Open **T1WinBridge** from the Start menu. In v0.3.2 and earlier, look for
**Fingerprint Sign-in for Boot Camp**. The app supports up to three
Windows accounts, two fingerprints per account and five in total. Hardware
testing covers up to three fingerprints. Enroll each user before adding extra
fingerprints.

- **Add an account.** Choose **People > Add a person**. The user enrolls their
  fingerprint and enters their own Windows password. At first sign-in, select
  the account, then **Sign-in options > Fingerprint**.
- **Add or replace a fingerprint.** Choose **Add a finger** for your account or
  select another account under **People**. If both slots are full, use
  **Remove a finger** first.
- **Change a password.** After changing your Windows password, update it under
  **People** by selecting the account and choosing **Change password**.
- **Remove an account from T1WinBridge.** Under **People**, select the account and
  choose **Remove person**. This leaves the Windows account intact.

## Troubleshooting

If enrollment fails or Touch ID stops working, note the exact error code
(for example, `0x40000005`). Close the enrollment window and run diagnostics
before restarting. You can check the T1's USB configuration and drivers without
reinstalling T1WinBridge.

**v0.4.0 and later** include the command. Open PowerShell as administrator and run

```powershell
& "C:\Program Files\T1WinBridge\t1winbridge.exe" diagnose
```

If you prefer to skip PowerShell, extract `T1WinBridge-Diagnostics-<version>.zip`
from the [latest release](https://github.com/MustafaSabur/T1WinBridge/releases/latest).
Right-click `Check-T1.cmd` and choose **Run as administrator**.

**v0.3.2 and earlier** need a separate download. Extract
[T1Login-Diagnostics.zip](https://github.com/MustafaSabur/T1WinBridge/releases/download/v0.3.2/T1Login-Diagnostics.zip)
to a new folder, open PowerShell as administrator in that folder and run

```powershell
.\t1login.exe diagnose
```

The command is read-only and sends nothing online. Review the output, then
[file a bug report](https://github.com/MustafaSabur/T1WinBridge/issues/new?template=bug.yml)
with the output and what went wrong. Leave out the PowerShell prompt and folder path.

## Uninstall

Have all other users save their work and sign out. In **Windows Settings > Apps >
Installed apps**, find **T1WinBridge** (**Fingerprint Sign-in for Boot Camp**
in v0.3.2 and earlier) and choose **Uninstall**.
This removes T1WinBridge's saved fingerprints and passwords. Complete the shutdown
when prompted to restore Apple's Touch Bar controls.

## Documentation

- [Troubleshooting and recovery](docs/Recovery.md)
- [How T1WinBridge works](docs/Details.md)
- [Hardware test results](docs/Details.md#measured)
- [Build from source](docs/Details.md#build-it-yourself)

[MIT license](LICENSE). Built on [T1Bridge](https://github.com/standardagents/t1bridge).
T1WinBridge is an independent project with no affiliation to Apple or Microsoft.

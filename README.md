<img src="assets/icon.svg" width="96" alt="">

# Fingerprint Sign-in for Boot Camp

T1Login lets you sign in to Windows 11 and unlock your MacBook Pro with Touch ID.
It also provides [Touch Bar controls](docs/Details.md#touch-bar) for brightness,
volume, media playback and function keys while the sensor is active.

**17-second demo** · Unlocking Windows 11 with Touch ID and adjusting the
volume on a 2016 MacBook Pro.

https://github.com/user-attachments/assets/6a613275-da72-4e9e-9997-464bd6673ea2

## Compatible Macs

| MacBook Pro with Touch Bar | Model identifier | Status |
| --- | --- | --- |
| 15-inch, 2016 | `MacBookPro13,3` | Tested |
| 13-inch, 2016 | `MacBookPro13,2` | Experimental |
| 13-inch, 2017 | `MacBookPro14,2` | Experimental |
| 15-inch, 2017 | `MacBookPro14,3` | Experimental |

On experimental models, Setup asks for confirmation before continuing.
Touch ID or the Touch Bar may stop working. Keep the [recovery guide](docs/Recovery.md)
on another device and make sure you know your Windows password.
[Report a test result](docs/Details.md#reports-from-other-macs) to help verify compatibility.

## Requirements

- Windows 11 (64-bit) with Apple's Boot Camp drivers on a Mac listed above.
- Administrator access to install T1Login and manage fingerprints.
- A Windows password for each account. A PIN alone is insufficient. Use a local
  account if possible. [Microsoft account sign-in](docs/Details.md#microsoft-accounts)
  remains unverified.

## Good to know

T1Login uses a custom Windows credential provider for sign-in and unlock. It
doesn't enable Windows Hello in apps or on websites. You can still sign in with
your password or PIN.

**Use a unique Windows password.** T1Login stores an encrypted copy on the PC.
An administrator can recover it, as can someone with physical access to an
unencrypted disk. See [who can access your data](docs/Details.md#who-can-do-what).

## Install

1. Download `FingerprintSignIn-Setup` from the [latest release](https://github.com/MustafaSabur/T1Login/releases/latest).
   The installer is unsigned. Review the [Windows security settings](docs/Details.md#what-you-need)
   if Windows blocks it.
2. Run Setup, enroll a fingerprint and test it on the lock screen. Rest your finger
   lightly on the sensor. Pressing the power button puts the Mac to sleep.

**Using macOS on the same Mac?** Enroll your fingerprint separately in Windows.
If T1Login reports an existing fingerprint during initial enrollment, try a
[full shutdown](docs/Details.md#fingerprint-enrollment-and-macos) before changing any macOS settings.

## Manage accounts and fingerprints

Open **Fingerprint Sign-in** from the Start menu. T1Login supports up to three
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
- **Remove an account from T1Login.** Under **People**, select the account and
  choose **Remove person**. This leaves the Windows account intact.

## Troubleshooting

If enrollment fails with `0x40000005` or Touch ID stops working, you can check
the T1's USB configuration and drivers without reinstalling T1Login.

1. Download [T1Login-Diagnostics.zip](https://github.com/MustafaSabur/T1Login/releases/download/v0.3.2/T1Login-Diagnostics.zip)
   and extract it to a new folder. The v0.3.2 installer doesn't include this command.
2. Close the enrollment window. Open PowerShell as administrator, change to the
   extracted folder and run the following command.

```powershell
.\t1login.exe diagnose
```

The command is read-only and sends nothing online. Review the report, then
[open a GitHub issue](https://github.com/MustafaSabur/T1Login/issues/new) with
the output and what went wrong. Leave out the PowerShell prompt and folder path.

## Uninstall

Have all other users save their work and sign out. In **Windows Settings > Apps >
Installed apps**, select **Fingerprint Sign-in for Boot Camp > Uninstall**.
This removes T1Login's saved fingerprints and passwords. Complete the shutdown
when prompted to restore Apple's Touch Bar controls.

## Documentation

- [Troubleshooting and recovery](docs/Recovery.md)
- [How T1Login works](docs/Details.md)
- [Hardware test results](docs/Details.md#measured)
- [Build from source](docs/Details.md#build-it-yourself)

[MIT license](LICENSE). Built on [T1Bridge](https://github.com/standardagents/t1bridge).
T1Login is an independent project with no affiliation to Apple or Microsoft.

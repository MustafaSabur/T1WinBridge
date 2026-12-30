# T1WinBridge in detail

This guide covers v0.4.2. For v0.3.2 and earlier, see the
[v0.3.2 documentation](https://github.com/MustafaSabur/T1WinBridge/blob/v0.3.2/docs/Details.md).
Uninstall that version and shut down fully before installing a newer one.
You will need to enroll again.

- [What works](#what-works)
- [What it changes on your PC](#what-it-changes-on-your-pc)
- [Parts](#parts), [rules](#rules), [signing in](#signing-in), [people](#people) and
  [Microsoft accounts](#microsoft-accounts): how it works and why
- [Who can do what](#who-can-do-what)
- [Touch Bar](#touch-bar) and [driver links](#driver-links)
- [Measured](#measured) and [still open](#still-open)
- [Setup and Uninstall](#setup-and-uninstall)
- [Commands and sensor tests](#commands-and-sensor-tests)
- [Build it yourself](#build-it-yourself)
- [Reports from other Macs](#reports-from-other-macs)

## What works

Hardware testing used a 15-inch 2016 MacBook Pro (`MacBookPro13,3`) running
Windows 11. See [measurements](#measured) for the test conditions and
[open questions](#still-open) for the remaining compatibility checks.

| Feature | Result |
| --- | --- |
| Unlock | 31 successful unlocks in 31 attempts with an enrolled fingerprint |
| Sign-in | Verified after sign-out, restart, standard shutdown and full shutdown. A work account could not sign in by finger after a restart or full shutdown, see [Microsoft accounts](#microsoft-accounts) |
| Sensor readiness | About 2 seconds after locking Windows and 10 seconds after service startup on a cold boot |
| Unrecognized fingerprint | Access denied. Five consecutive failures require a password or PIN |
| Enrollment | Three fingerprints enrolled across two accounts |
| Touch Bar | Escape, brightness, keyboard backlight, media and volume controls, plus F1–F12 while holding Fn |
| Uninstall | An earlier uninstaller restored Apple's Touch Bar controls after a full shutdown. See [current test coverage](#still-open) |

### What you need

- A [2016 or 2017 MacBook Pro with a T1 and Touch Bar](../README.md#compatible-macs).
  Only `MacBookPro13,3` has been tested on Windows. Macs without a Touch Bar and
  Macs with a T2 or Apple silicon are not supported.
- Windows 11, 64-bit, installed with Boot Camp and Apple's drivers.
- Administrator access for installation and fingerprint management. Other users
  can use standard Windows accounts.
- A Windows password for each account. A PIN alone is insufficient. A local
  account is recommended. See [Microsoft accounts](#microsoft-accounts).
- The installer is unsigned. If Smart App Control blocks it, review **Windows
  Security > App & browser control**. Disabling Smart App Control reduces
  protection for all apps. Review [Microsoft’s guidance](https://support.microsoft.com/en-us/windows/security/threat-malware-protection/smart-app-control-frequently-asked-questions)
  before changing this setting.

### Fingerprint enrollment and macOS

T1WinBridge checks the fingerprints currently visible to the T1 during first
enrollment. It does not read the list of fingerprints saved in macOS.
If the T1 reports an existing fingerprint, enrollment stops without saving
a new one. The message alone cannot identify where the fingerprint came from.

If this happens, hold **Shift** while selecting **Shut down** in Windows.
Start Windows again and retry enrollment. If the warning persists, record the
error code and [report it](#reports-from-other-macs). Compatibility with
active Touch ID enrollments in both operating systems remains unverified.

## What it changes on your PC

- Adds one Windows service, `T1WinBridge`, the folder `C:\Program Files\T1WinBridge`, an entry
  in Windows Settings > Apps, and one in the Start menu.
- Adds a Touch ID option to the sign-in and lock screen, for each person who has a saved
  finger. Password and PIN stay.
- Links five internal T1 functions to Windows' own WinUSB driver: three for the sensor and
  two for the Touch Bar.
- Keeps the T1 in its full USB mode, which the sensor needs, and draws the
  [Touch Bar](#touch-bar) itself. Uninstall ends both.
- Stores the fingerprint data and the Windows password of each of these people in
  `C:\ProgramData\T1WinBridge.Private`, encrypted, and readable only by administrators and
  SYSTEM.
- Keeps its settings in the registry under `HKEY_LOCAL_MACHINE\SOFTWARE\T1WinBridge`, with the
  Windows IDs (SIDs) of their accounts. Uninstall deletes them.
- Copies Apple's T1 files to `C:\ProgramData\T1WinBridge.Backup`, just in case. Uninstall
  deletes this copy after it saw that the originals are still in their place.
- Sets the light under the keyboard if Boot Camp's program does not, see
  [Touch Bar](#touch-bar).
- Pauses Windows' Diagnostic Policy Service when the T1 has to switch, because it blocks
  that: before the first finger is saved, after an error, and for Uninstall. It starts again
  within two minutes, or after half an hour if the screen stays locked. Windows'
  troubleshooters, and its record of app and battery use, miss that time.
- Closes Boot Camp's own program, `Bootcamp.exe`, at those same moments, because it keeps the
  T1's light sensor open, and then Windows refuses the switch. It runs once for everyone who
  is signed in. When the T1 is done, it is started again with the rights it had. If that does
  not work, it is back at that person's next sign-in. The light under the keyboard can blink.

It never writes to the EFI partition, where Apple keeps the T1's own data. It reads there in
a way that does not even make Windows note the date.

It sends nothing over the internet itself. For a [Microsoft account](#microsoft-accounts),
Windows checks the password with Microsoft.

## Parts

```
sign-in tile              ──► T1WinBridge service (SYSTEM) ──► engine ──► T1 over USB
app, t1winbridge (admin)  ──►          │
                                   ├─► helper that draws the Touch Bar ──► T1 over USB
                                   └─► protected folder: fingerprints, passwords, log
```

- `tile` is a credential provider: a small DLL that Windows' sign-in screen loads.
  It shows what to do and passes messages on. It decides nothing, has nothing to
  type in, and does not hide other sign-in options.
- `engine` talks to the T1. It switches the T1 to its full USB mode and back, keeps
  a session ready for several scans, pauses the diagnostics service for a switch, and
  undoes unfinished switches. Its older name was T1Windows, and a few names in the code
  still say so.
- `service` decides when the sensor may be used. Its rules do not depend on
  Windows or the T1, so they are tested with a simulated T1. The app you open from the
  Start menu and the `t1winbridge` command are in the same folder. Both ask the service, but
  two things happen in the app or the command itself: making or removing the driver links,
  and turning the sign-in option on or off. Fingers and passwords are the service's work
  alone.

## Rules

1. **A match only says which finger it was.** No way is known for the T1 to sign a result.
   So a match never leaves the service as proof. The service itself releases the
   password, only to Windows' sign-in screen, see "Signing in" below.
2. **One request, one scan.** Each scan has its own number. Late, repeated or
   unknown answers never count as a match. A late wrong finger does count as wrong.
3. **A match counts only after the T1's security session closed cleanly.** That
   is the session that scanned the finger.
4. **Nothing runs without a reason.** A check starts when the tile is selected on
   the sign-in screen. Windows also selects it by itself, if it was used last.
   A test must be queued by an administrator, and leaves the queue before it
   starts, so a crash cannot repeat it. One thing the service starts by itself: after a
   start it loads what the T1 lost, its keys and the saved fingerprints. That takes some
   8 seconds. Whoever is at the sign-in screen sooner waits for the rest of it. It scans
   nothing, and runs only if a password is stored. After an ordinary **Shut down**, Windows'
   fast startup wakes the service instead of starting it. So the same runs after a wake-up
   with nobody signed in, unless a check came first. It is written down before it begins.
   If Windows crashes during it, it does not run again until a check went well.
5. **Load the T1's keys only when they are missing.** The T1 seems to have room for
   some 64 loads, and then takes no more until it starts anew (T1Bridge issue 14).
   T1Bridge loads them after every touch, and so did this program at first. But the
   T1 checks its keys itself before it arms the sensor. So this program asks it to
   scan, and loads the keys only if the T1 says it has none.
6. **Stop early.** Two failures in a row, or one lock-up code, block all checks until
   Windows is started again. After one error, or six checks within two minutes, the
   T1 gets 20 seconds of rest. After a normal check it gets none: T1Bridge needs none
   either. If the link to the T1 does not come up at all, that costs a rest, but does not
   count as a failure: then its security chip was not asked anything.
7. **Write down a change before making it.** After a crash the service undoes
   only what this program wrote down itself.
8. **One keeper for the fingerprints.** The T1 moves an anti-replay record forward
   during use. Two live copies would drift apart. So only the service has them. It saves
   every finger itself, and no backup holds one.
9. **No guessing whose finger it is.** A finger opens only the account that is written down
   as its owner. One without an owner opens nothing, also if only one person is listed.

## Signing in

Everyone with a saved finger and a stored password has a Touch ID option, the tile, under
their own name. One check serves all of them. So any saved finger works, whoever's name is
on the screen.

1. The tile connects to the service. The service accepts only `LogonUI.exe` from
   `System32`, running as SYSTEM on the Mac's own screen, while that screen is
   locked or waiting for a sign-in. The tile in turn checks that it reached the
   real service. It says which accounts this screen can open, so that no password is
   released that the screen cannot use.
2. The service runs one check of up to five touches or 90 seconds. Leaving the
   tile stops it. Going to another person's tile does not. If nobody touched the sensor, the
   tile starts the next check by itself as soon as someone uses the keyboard or trackpad. It
   does that at most five times in a row, so a pointer that never rests cannot wear out the T1.
   After each wrong finger the tile says how many tries failed and how many are left.
   Windows' lock screen picture may still cover it at that moment. Then the tile presses
   Ctrl once, which takes the picture away and types nothing. The picture is on a desktop
   of its own, so the key press has to go there. After a good finger there is no need:
   Windows signs in from behind the picture.
   After the fifth wrong finger the tile says so, and everyone's tile leaves the screen after
   2.5 seconds. Windows then shows the password or PIN. A tile cannot select another way to
   sign in, so this is the only way. It stays if you already chose one yourself.
3. After a match the T1 has named the finger, and the service's own record says whose it
   is. The service looks again: is the screen still locked, is the same sign-in screen
   still there, and can it open this person's account? It writes down that it releases
   this person's password, and sends it with the Windows ID (SID) of the account. One
   connection gets at most one release.
4. The tile compares that ID with its own, and hands the password over only under that
   person's name. Windows signs in with it, or refuses it. The tile wipes it either way, or
   after ten seconds if Windows does not ask for it.

**If the screen shows another account.** The sign-in tile asks Windows to
select the account associated with the fingerprint. If Windows keeps the
current selection, choose your own account. The tile retains the match for
20 seconds so you can switch accounts without touching the sensor again.

Two settings of Windows limit this. If switching between users is turned off, only the
person who locked the screen can open it again. If the sign-in screen shows no names, it has
no Touch ID either, because each tile belongs to a name.

Limits that hold until someone signs in with password or PIN:

- **Five wrong touches in a row**, also across restarts: Touch ID stops for everybody,
  because the T1 cannot say who a wrong finger belongs to. It works again after one of the
  people with a saved finger has signed in. The sign-in that Windows does by itself after an
  update does not count.
- **25 wrong touches since your own last sign-in**: only you are stopped, with all your
  fingers. A sign-in of somebody else does not clear this count. Otherwise a listed person
  could try to pass for you without end.
- **One release at a time**: no second release of a person's password until Windows has
  confirmed the first with a real sign-in of that person. The others can go on.
- **A password Windows refused** is not sent again, so a changed password cannot
  lock the account. Only storing the new one ends this, in the app or with
  `t1winbridge password`. This too stops only that one person.

**The stored passwords.** They are in the service's folder, encrypted for SYSTEM,
each next to the account's Windows ID (SID) and no name. Windows checks a password before
it is stored, and it has to open exactly that account. Storing or deleting one leaves the
others as they were. None is ever part of a backup, a log or an error message. The service
and the tile wipe their own copies after use. Windows' own copies are up to
Windows.

**If the tile breaks the sign-in screen.** It counts how often it was loaded
without a sign-in, also across restarts, and refuses to load after three times.
Only a sign-in clears the count. It never loads in Safe Mode or in another
program than the sign-in screen. All waiting happens on a separate thread, so a
hanging service cannot freeze the screen. The other ways back are in
[Recovery.md](Recovery.md).

## People

The installing administrator enrolls first. To enroll another Windows account,
open **T1WinBridge > People > Add a person**. Each user touches the
sensor and enters their own Windows password.

To enroll a second fingerprint, choose **Add a finger** on the home screen
or select an account under **People**. The existing password stays in use.

**Enrollment limits.** T1WinBridge tracks up to five fingerprints across three
Windows accounts, with a maximum of two per account. The T1 reports a larger
capacity, but the fingerprint list available through T1Bridge has five entries.
Hardware testing covers three fingerprints. Enroll each user before adding
extra fingerprints. If the sensor rejects an additional enrollment, the
existing fingerprints remain available.

Only administrators can manage enrollment. The service uses the following steps.

1. **Check for duplicates.** After the first enrollment, the service checks
   that the fingerprint is unique across accounts.
2. **Enroll.** The T1 saves the fingerprint without an account assignment.
   An unassigned fingerprint cannot authorize sign-in.
3. **Verify.** A second scan must match the new fingerprint before the
   service associates it with the Windows account. Interrupted enrollments
   leave unassigned records for cleanup on the next change.
4. **Save the password.** Sign-in requires a stored password for the account.

Keep the desktop active during enrollment. Locking Windows, switching users,
closing the app or putting the Mac to sleep cancels enrollment.

The T1 groups all fingerprints under one biometric user. The service maps each
fingerprint to a Windows security identifier (SID), so renaming an account
preserves its association. The initial lock screen test verifies the shared
credential provider during setup.

**Removing an account** deletes its stored password and revokes access for
all its fingerprints. If the sensor is busy, the next enrollment completes
fingerprint cleanup. To remove the last account, uninstall T1WinBridge.
**Turn off** or **Turn off for all** disables fingerprint sign-in for every
account while preserving enrollment data.

**Removing a fingerprint** revokes its access immediately and keeps the
account password. If the T1 cannot remove the fingerprint, new enrollments
may be blocked until cleanup succeeds. Removal cancels any pending scan.
To replace the only fingerprint on an account, enroll the replacement first.

**If a Windows account is deleted**, its fingers open nothing any more. The list then says
that the account is gone, and you can remove it there.

## Microsoft accounts

**Use a local Windows account when possible.** Microsoft account sign-in is
unverified. In testing, Windows rejected the password with error 1326. The
account had no prior password sign-in on the device, and Windows Hello-only
sign-in was enabled. The cause remains undetermined.

**Work and school accounts** (Microsoft Entra ID) work only in part. In one test with
0.4.1, a finger unlocked such an account and switched to it while it was signed in. After
a restart and after a full shutdown it did not, and the cause is not known yet. Sign in
with the password or PIN first.

T1WinBridge stores an encrypted copy of the account password. A Microsoft account
password may also grant access to email and files online.

- **The name.** On this PC a Microsoft account also has a short name, but Windows knows the
  password under that name only after somebody typed it here. A PIN does not count. So the
  service and the tile use the mail address, as Microsoft's
  [example](https://github.com/microsoft/Windows-classic-samples/tree/main/Samples/CredentialProvider)
  does. The address is asked from Windows each time, and is not stored or logged.
- **The first check needs the internet.** After that Windows can compare the password with its
  own copy.
- **A new password.** Windows may go on accepting the old one on this PC for a while. Save the
  new one in **T1WinBridge** anyway.
- **An account without a password** cannot be used, because there is nothing to sign in with.
  You can add one on account.microsoft.com under **Security**.
- **"Only allow Windows Hello sign-in for Microsoft accounts"** in **Windows Settings >
  Accounts > Sign-in options** takes the password off the sign-in screen. Whether it also
  stops this program is not known yet.

If Windows refuses the right password, turn that setting off, and sign in to Windows once with
the password, not with the PIN. Then try again. The error number is in `t1winbridge results`.

## Who can do what

| Who | Can |
| --- | --- |
| Ordinary program | Not sign in, and not get the password: it cannot open either channel or the folder. But Windows' default rights may let it open the T1's USB functions while the service does not use them, and so disturb Touch ID |
| Someone at the locked Mac | Try five touches, then the password or PIN is needed. But if the disk is not encrypted, they can start the Mac from a USB stick and get everyone's stored password, see the last row |
| Person with a saved finger | Open their own account with it, and no other one |
| Administrator | Add and remove people and fingers, store and delete passwords, queue tests and read results. They can also save a finger of their own under another person's name, which then opens that person's account. With some effort also read everyone's stored password, because an administrator can act as SYSTEM |
| Anyone with a copy of the disk | Get SYSTEM's keys, unless the disk is encrypted. These Macs have no TPM, so BitLocker is usually off |

The last two rows are why a stored password must be used nowhere else. Tell that to everyone
you add.

## Touch Bar

In Boot Camp mode the T1 manages the Touch Bar, but the fingerprint sensor
is unavailable. T1WinBridge keeps the T1 in full USB mode so Windows can access
Touch ID, and renders the Touch Bar controls itself. This avoids switching
modes on every scan. After a mode switch, the original Touch Bar controls
require a full shutdown to resume.

- The service starts itself a second time, as `T1WinBridgeService.exe bar`, for the Mac's own
  screen. If that helper stops, the service starts it again. If you change to another user, a
  new one starts there, and the bar can be dark for a moment.
- The bar gets dim after 60 seconds in which nobody used the Mac, and dark after 75, as
  with Boot Camp's own drivers.
- If you chose F1 to F12 as the normal keys in Boot Camp's settings, they come first here
  too, and fn shows the others. Everyone has their own setting for that.
- esc stays esc, also with fn. With Boot Camp's own drivers, fn and esc together are Pause.
- Without this program running, the bar has no keys. That is so in Safe Mode, and in the
  first seconds after a start.
- **The light under the keyboard.** Boot Camp's own program, `Bootcamp.exe`, sets it. In a
  bright room it turns the light off, and the two light keys do nothing. While it runs, this
  program passes the two keys on, and sets the light itself only in the first 20 seconds
  after a wake-up, because Boot Camp's program is not ready sooner.
- If Boot Camp's program does not run, or never finished its start, this program sets the
  light: at half until you press a light key, and off with the screen. That is also so on the
  sign-in screen, where Boot Camp's program never runs. There you get the level you last had.

**How it notices fn, and what it sees of your typing.** Windows does not tell programs
about fn. Apple's keyboard driver only signals that something changed on the keyboard. So
the helper also asks Windows for key presses on the built-in keyboard: a signal without a
key press is fn. Of the last key it keeps the time and which of four kinds it was: an arrow,
Backspace or Return; what fn makes of those; a key like Shift or one that came up; or any
other. Which key it was is known only while that key is held, because Windows repeats it
then. It is never saved, logged or sent anywhere. On the sign-in screen, and when Windows
asks for permission, the helper gets no keys at all. So fn does not change the bar there.

## Driver links

The service talks to three internal T1 functions through Windows' own WinUSB
driver. The app makes those links before the first finger is saved, because no driver package
names the T1. The two functions of the Touch Bar get the same driver, and Uninstall gives
them their own back. Windows can drop such a choice whenever another WinUSB driver is
installed, such as Apple's for an iPhone.

- `status` shows whether the links are present, and tests refuse to start
  without them.
- `t1winbridge repair` restores them. It proves they work without opening the T1's
  security chip.
- `t1winbridge status` also shows how the last change of the links went, with what Windows said
  about each function. That line is in the registry, in
  `HKEY_LOCAL_MACHINE\SOFTWARE\T1WinBridge`, and holds nothing about you.
- After the links are removed, Windows shows two of the functions without a driver and
  without a problem code. Its documentation says code 28. Both are accepted. A function that
  runs, or that has another driver, is never touched.
- The lasting fix is a small driver package that names the three functions. It
  has no code of its own, but it must be signed. See
  [driver/README.md](../driver/README.md). It is not finished.

## Measured

These measurements come from a single `MacBookPro13,3`. Unless marked 0.3.1 or 0.4.1,
results are from an earlier single-account build. The sample size is too
small to estimate long-term reliability.

| Test | Result |
| --- | --- |
| Sensor test on the desktop, saved finger | Recognized, 2 of 2 |
| Sensor test on the desktop, finger of the other hand | Rejected, 3 of 3 |
| Sensor test on the lock screen | Recognized at the first touch, 1 of 1 |
| Sensor test right after waking from a short sleep (S3) | Recognized at the first touch, 1 of 1 |
| Sensor test after a restart, before anyone typed a password | Recognized at the first touch, 1 of 1. Windows had signed the owner in by itself after an update and locked the screen, so this was not a true "nobody signed in" |
| Unlock through the tile | Signed in, 31 of 31, always at the first touch of the saved finger |
| The same, after one to three wrong touches | Signed in, 8 of those 31 |
| The same, right after a short sleep | Signed in, 1 of those 31. The Touch Bar came back 2 seconds after waking |
| Five wrong touches on the lock screen | All rejected, and the check ended. Signing in with password or PIN worked |
| Sign in through the tile after a sign-out | Signed in, 1 of 1 |
| Sign in through the tile after a restart, nobody signed in | Signed in, 1 of 1 |
| The same after an ordinary shutdown, with fast startup | Signed in, 1 of 1 |
| The same after a full shutdown | Signed in, 1 of 1 |
| All keys on the Touch Bar | They work, at the first touch. The light keys also without Boot Camp's own program |
| Unlock with the password while the tile was waiting | Worked. The check stopped |
| Locked and left alone | The check stopped after 90 seconds and none started by itself. At a key press after four minutes it started again |
| Loading the keys after every touch, as before | The T1 refused after about 66 loads since the restart, and Touch ID stopped |
| Loading them only if missing, on that same T1 in that state | 80 scans in a row, then two sign-ins and six wrong touches, without one load |
| Additional fingerprint, 0.3.1 | Enrolled and verified on the first attempt |
| Multi-account enrollment, 0.3.1 | Enrollment canceled correctly on sleep and succeeded on retry |
| Replacing 0.3.1 after a full shutdown, 0.4.1 | Installed. A local and a work account each enrolled a finger |
| Unregistered finger, 0.4.1 | Refused. Password and PIN still worked |
| Unlock and Touch Bar after a short sleep, 0.4.1 | Worked, with the brightness, volume, media and function keys |
| Switching between those two accounts, 0.4.1 | Signed in by finger, 10 switches in a row |
| Sign in to the local account after a restart and after a full shutdown, 0.4.1 | Signed in |
| The same with the work account, 0.4.1 | Did not work, see [Microsoft accounts](#microsoft-accounts) |
| Sign-in screen crashes or hangs | None observed |

Time until "Touch the sensor":

| Situation | Time |
| --- | --- |
| Locking the screen | 1.7 s |
| Only the check, also right after a short sleep or an ordinary shutdown | 0.8 to 0.9 s |
| After a full shutdown, from the start of the service. It loads the keys and the fingerprint first | 10.5 s |
| Locking, in older versions that switched the T1 for each check | 2.5 to 4.1 s |

Where it goes, in milliseconds:

| Part | Time |
| --- | --- |
| Windows shows the tile, only when locking | 560 to 730 |
| Pause the diagnostics service, only before a switch | 830 |
| Switch the T1, only after an error | 1060 to 1160 |
| Load the keys, only if the T1 lost them | 850 |
| Load the keys and the fingerprint, once after a start | 7600 to 8400 |
| Look which fingerprint is loaded | 140 to 170 |
| Open the security session and arm the sensor | 570 to 620 |
| From the match to handing over the password | 20 |
| From a wrong finger until the sensor is ready again, with time to lift it | 1500 |

Windows opens the desktop within 0.3 seconds after the match.

What made it this fast:

- **The keys are loaded only if the T1 lost them**, see rule 5. They survive a switch, and
  a restart of the service.
- **The password goes to Windows as soon as the security session that scanned the finger has
  closed**, without waiting for the rest of the link to the T1.
- **The T1 stays in full mode**, see [Touch Bar](#touch-bar). Only a check after an error
  starts with a switch.
- **The service loads the keys and the fingerprint right after a start**, see rule 4. Before,
  that began only when the first person touched a key at the sign-in screen.
- **Windows' diagnostics service stays paused after a switch**, for up to half an hour
  while the screen is locked. It cannot stop in about its first twelve seconds, so
  starting it too early delays everything after it.
- **No fixed rest after a normal check.** Only errors and many checks in a row cost
  a rest.

Other things learned:

- The T1 numbers its USB texts anew each time it starts. The network address that the
  sensor's link needs was text 10 for days, and then text 9 after a restart. So this program
  looks up the number each time. The first version did not, and Touch ID was off until the
  next restart.
- After a restart or a full shutdown the T1 no longer has its keys and the saved fingerprint.
  After an ordinary shutdown of four minutes, with fast startup, it still had both.
- If its user is selected again (command `0x31`) while fingers are loaded, the T1 lets go of
  all of them until they are loaded again. So a finger is added or taken out without that, as in
  T1Bridge. A version before the first release did select it, and could not save a second one.
- Pressing the sensor instead of touching it puts the Mac to sleep. The service then
  stops the check in about 6 seconds.
- The keyboard can report input by itself just after a check. The tile ignores it for
  three seconds.
- Windows can start a session by itself after an update. So a new session counts as
  a real sign-in only after 20 seconds, or at once if it starts within 30 seconds of
  a release of that person's password. If the person was signed in already, Windows only says
  that their session is on the screen again. That counts in the same way.

## Still open

The following scenarios need further hardware testing.

- Sign-in to a work or school account after a restart or shutdown, automatic account
  selection and [Microsoft account authentication](#microsoft-accounts).
- More than three fingerprints, individual fingerprint removal and matching
  after a full shutdown.
- The current uninstaller in normal and Safe Mode, including shutdown with
  multiple active sessions.
- Updating from 0.4.0, and Setup's stop when the old version is still installed. That
  check found 0.3.1 when run on its own, but was not tried in the 0.4.1 installer.
- Sign-in screen crash recovery, currently covered by simulation.
- Initial driver setup on a Mac with no prior installation, Touch Bar
  controls on additional models and interaction with other Touch Bar software.
- Enrollment and unlock on the 13-inch 2016 Mac after the v0.4.2 camera check
  change. See [issue #2](https://github.com/MustafaSabur/T1WinBridge/issues/2).
- Long-term use, repeated lock cycles, extended sleep and hibernation.
- The observed limit of approximately 64 key loads per boot. Each `keys`
  log entry represents one load. Expect two at startup and few thereafter.

## Setup and Uninstall

They are ordinary wizards made with [Inno Setup](https://jrsoftware.org/isinfo.php), which
copies the files, makes the entry in Windows Settings > Apps, and removes both again. For
everything else they run `t1winbridge setup`, so that part is tested like the rest.

1. **Before the first page**, Setup stops if it finds the old Boot Camp fingerprint
   app, its service, or a change to the T1 that its uninstaller could not undo. Only the
   old version can undo that. It then checks for a known T1 Mac and an enabled Windows
   recovery menu, the way into Safe Mode. On an untested T1 Mac it shows the model
   identifier and asks whether to continue. The default is **No**. Silent installation
   stops on these Macs. The same checks apply to updates.
2. **Before copying**: Apple's T1 files are copied to `C:\ProgramData\T1WinBridge.Backup` and
   compared with the originals. No command changes these files, but one of them, `FDRData`,
   is made for this one Mac and cannot be downloaded. An older version of the service stops.
3. **After copying**: the service is added and started. The sign-in screen is not
   changed yet.
4. **The app** saves your finger and your password, and puts Touch ID on the lock screen for
   a try, in memory only: a restart removes it. Only after the finger signed you in once
   can you keep it. Then you can add other [people](#people).

To go back to an older version, uninstall first, and shut down as the last page says. The
fingers have to be saved again.

Updates between T1WinBridge builds keep saved fingers and passwords. If another person is signed in, their
sign-in screen can still have the old tile open. Then Setup asks for a restart, and you
choose when.

Uninstall is in **Windows Settings > Apps**, and also in the program's own folder. It asks
once. Then it takes Touch ID off the sign-in screen first, so that screen is back to normal
whatever happens next. After that it deletes all passwords, the service, the driver links and
all fingerprints, and puts the T1 back in Boot Camp mode. The copy of Apple's T1 files goes
too, if `FDRData` on the EFI partition is still the same and no other file is missing or
empty there. Otherwise Uninstall says so and leaves the copy. Apple's program in the T1 draws
the Touch Bar again after a complete shutdown, so the last page offers that. In Safe Mode the
T1 cannot be switched. Then the sensor's driver links stay, where they do nothing by
themselves, and the T1 goes back at the next start.

It never forces the shutdown. While another person is signed in, Windows refuses it, because
that person could lose their work. Then Uninstall says so. Let the other person sign out, and
try again. Or do it later: hold Shift while you choose **Shut down** in the Start menu.

Setup and Uninstall wait until the app is closed, also if another person has it open.

If the service cannot be stopped, Uninstall stops too and keeps the files, so you can
restart and try again. If a change to the T1 is written down and nobody has undone it yet,
Uninstall says so and leaves that note, so that a new Setup can still undo it.

Inno Setup calls its uninstaller `unins000.exe` and has no pages for it. So Setup gives it a
better name, and the pages are in `installer\Setup.iss`. There is no quiet way in the list of
installed apps, because the Touch Bar needs that last step. For a removal without questions,
run this in PowerShell as administrator, and then shut the Mac down with `shutdown /s /t 0`.
Windows refuses that too while another person is signed in.

```powershell
Start-Process -Wait "C:\Program Files\T1WinBridge\Uninstall T1WinBridge.exe" "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART"
```

## Commands and sensor tests

The app does what you need. By hand, in an administrator terminal in
`C:\Program Files\T1WinBridge`:

| Command | What it does |
| --- | --- |
| `.\t1winbridge status` | Shows what the service is doing |
| `.\t1winbridge diagnose` | Prints a read-only report of the T1's USB configuration, drivers and last result codes |
| `.\t1winbridge results` | Shows the log, with how long each part took |
| `.\t1winbridge people` | Shows who has a finger and a password here |
| `.\t1winbridge enroll [account]` | Saves the first or the second finger of this person. Ctrl+C stops it |
| `.\t1winbridge password [account]` | Stores the Windows password of this person. `password remove` deletes the passwords of everybody |
| `.\t1winbridge remove <account>` | Removes this person's fingers and password. With `1` or `2` behind it, only the finger that was saved first or last |
| `.\t1winbridge test now` | One sensor test that never signs in. Also `lock`, `resume` and `boot`: at the next lock, wake-up or restart |
| `.\t1winbridge repair` | Restores the driver links, also if making them was interrupted |
| `.\t1winbridge unlink` | Removes the driver links and gives the Touch Bar back to Boot Camp, after a complete shutdown |
| `.\t1winbridge tile try` | Puts Touch ID on the lock screen for a try. `tile on` keeps it, after a try that worked |
| `.\t1winbridge tile off` | Takes Touch ID off the sign-in screen for everybody, and leaves the rest |
| `.\t1winbridge backup verify <folder>` | Compares a copy of Apple's T1 files with its checksums. Setup's copy is in `C:\ProgramData\T1WinBridge.Backup\full`. `.\t1winbridge backup <new folder>` makes one on another drive. Keep it private. Saved fingers are not in it, because only this Windows can read them |

An account is a name or a SID. Without one, `enroll` and `password` are for the account that
is signed in. `status` and the log show no names. They say "person 2 of 3".

If something goes wrong:

- "Windows dropped the T1's driver links": run `.\t1winbridge repair` once. This can happen
  after another USB driver was installed, such as Apple's for an iPhone.
- Touch ID stops by itself after two failures in a row, or at once if the T1's
  security chip locks up. Then shut down fully: hold Shift while choosing Shut down. Do
  not keep trying.
- For everything else, also a dark Touch Bar, see [Recovery.md](Recovery.md).

## Build it yourself

```
powershell -ExecutionPolicy Bypass -File tools\Get-Compiler.ps1
tools\Build.cmd test
```

The first line downloads the compilers and Inno Setup, about 360 MB, into
`%LOCALAPPDATA%\T1WinBridgeBuild` and checks them against fixed checksums. The second builds
the programs and tests them against a simulated T1 and a simulated Windows. Neither
installs anything or needs administrator rights.

After that, `powershell -ExecutionPolicy Bypass -File tools\Package.ps1` creates
`T1WinBridge-Setup-<version>.exe` and `T1WinBridge-Diagnostics-<version>.zip` in
`build`. The Windows workflow keeps these files for seven days after a successful
branch push.

To look at the app without a T1 and without changing anything, run
`build\target\release\examples\demo.exe`, followed by `new`, `touch`, `password`,
`link`, `relink`, `refused`, `try`, `on`, `both`, `off`, `two`, `three` or `fail`.

| Folder | Contents |
| --- | --- |
| `engine` | Talks to the T1 over USB. `engine/t1bridge` holds files from T1Bridge |
| `service` | The background service, the app and the `t1winbridge` command |
| `tile` | The option on the sign-in screen (a credential provider) |
| `driver` | A driver package that could replace the hand-made links. Not finished |
| `installer` | The Setup and Uninstall wizards |
| `assets` | The icon and the pictures in the wizards |
| `tools` | Get the compilers, build, test, make the Setup file |

## Reports from other Macs

If you try an experimental model, please file a
[compatibility report](https://github.com/MustafaSabur/T1WinBridge/issues/new?template=compatibility.yml)
whether it works or fails. Mark any steps you skipped as **Not tested**. To have a specific
failure investigated, file a [bug report](https://github.com/MustafaSabur/T1WinBridge/issues/new?template=bug.yml).
You can find your model identifier under **System Model** in Windows System Information
(`msinfo32`).

After an error, close the enrollment window and run this in an administrator PowerShell
from `C:\Program Files\T1WinBridge`. For v0.3.2 and earlier, use the
[separate diagnostics download](../README.md#troubleshooting) instead.

```powershell
.\t1winbridge.exe diagnose
```

The report compares the current USB configuration, interfaces and driver settings with
what T1WinBridge expects when idle. The command does not switch modes, test a finger,
change drivers or upload anything.

Check **Last driver change attempt** even if the current checks pass. In releases
through v0.4.1, `0x40000005` means an idle check failed before the USB switch.
Starting in v0.4.2, the code identifies which check failed. For example, `0x40060005`
points to the camera (`MI_00`), `0x40070005` to the Touch Bar (`MI_02`) and
`0x40080005` to the light sensor (`MI_03`). Include the full code in your report.

You can leave the camera disabled in Device Manager (`MI_00 usbvideo, problem 22`).
T1WinBridge does not enable the camera or change its driver.
Both Boot Camp HID interfaces still need `hidusb` with problem 0.

Review the output and paste just the report into the bug report. It includes the Mac model
and Windows build but leaves out device instance paths, account names and sign-in times.
If you cannot run it, include your model, Windows build and the exact error instead.
Never share passwords, account names, personal paths, fingerprint data, your backup or
any `T1WinBridge` or `T1Login` folder in `C:\ProgramData`.

The T1 protocol comes from [T1Bridge](https://github.com/standardagents/t1bridge). This
project would not exist without it. How to draw on the Touch Bar was learned from Linux's
`appletbdrm` driver by Kerem Karabay. None of its code is used here.

The licenses of T1Bridge and the Rust libraries are in `THIRD-PARTY-NOTICES.txt`. Setup puts
them in `C:\Program Files\T1WinBridge\licenses`, with those of the compilers' own libraries,
which are also in the programs.

Touch ID, Touch Bar, MacBook Pro and Boot Camp are trademarks of Apple Inc. Windows is a
trademark of Microsoft.

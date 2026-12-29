# Trouble signing in?

Choose **Sign-in options** and sign in with your Windows password or PIN.
Then open **T1WinBridge** in the Start menu and choose **Turn off** or **Turn off
for all**, or remove it in **Windows Settings > Apps**. Only an administrator
can do that, and the change affects everyone who uses Touch ID on this Mac.

If you installed **Fingerprint Sign-in for Boot Camp** (v0.3.2 or earlier), use
[the original recovery instructions](https://github.com/MustafaSabur/T1WinBridge/blob/v0.3.2/docs/Recovery.md).
The folder and file names are different.

Keep this page on your phone. You need it when you cannot open it on the Mac. Is the disk
encrypted with BitLocker? Then keep its recovery key there too, because the blue menu can
ask for it.

## Touch ID works, but not for you

- **Nothing happens at your touch.** Choose your name, then **Sign-in options**, and then the
  fingerprint. Wait for "Touch the sensor". Next time it is chosen already.
- **The screen shows another name.** Choose your own name. If nothing happens then, touch the
  sensor again.
- **It asks for your password.** Sign in once with your password or PIN. After five wrong
  touches in a row, Touch ID stops for everybody until one of you did that.
- **You use a work or school account.** In testing, Touch ID did not sign in to a work
  account after a restart or shutdown. Use your password or PIN first. After that, Touch ID
  can unlock it. You do not have to enroll again or reinstall.
- **You have a new Windows password.** An administrator opens **T1WinBridge**,
  chooses **People**, opens your name and chooses **Change password**. You type the new one.
- **Fingerprint recognition is unreliable.** In **People**, select your account
  and choose **Add a finger**. If both slots are full, use **Remove a finger**
  first. Keep a working fingerprint enrolled while replacing the other one.
- **If the problem persists.** An administrator removes you under **People**, and adds you
  again. Are you the only one there? Then remove this program in **Windows Settings > Apps**,
  shut down the Mac as its last page says, and run Setup again.

## The sign-in screen does not work

It switches itself off after the screen was loaded three times without a sign-in, and
stays off until someone signs in. So first:

- The screen keeps closing and coming back: wait a minute.
- The screen hangs: hold the power button until the Mac is off, and start it again. Do
  this up to three times.

That needs no keyboard and no menu. Then sign in, open **T1WinBridge** and choose
**Turn off** or **Turn off for all**. Otherwise it is back the next time the screen is locked.

If it does not help, use Safe Mode. It does not run there.

1. Hold Shift while choosing Restart. No Restart button? Turn the Mac off while Windows
   is still starting, two or three times in a row. The next start opens the blue menu.
2. Choose Troubleshoot, Advanced options, Startup Settings, Restart, and press 4. The
   built-in keyboard may not work in the blue menu. Then use a USB keyboard.
3. Sign in to an administrator account with the **password**. A PIN may not work in Safe
   Mode.
4. Remove it: press Windows+R, type `C:\Program Files\T1WinBridge`, press Enter, and open
   **Uninstall T1WinBridge** in that folder.
5. Choose **Shut down now** at the end, then start the Mac again.

If Safe Mode does not start either, or Uninstall does not work there, open Troubleshoot,
Advanced options, Command Prompt in the blue menu, and take the file away that the sign-in
screen loads:

```
ren "C:\Program Files\T1WinBridge\T1WinBridgeTile.dll" T1WinBridgeTile.off
```

Windows skips a file that is missing. If the folder is not found, Windows is on another
letter there. Try `D:` instead of `C:`. Then start Windows, sign in, and remove the program
in **Windows Settings > Apps**.

**Want to be sure?** Practise steps 1 to 3 once while everything works, and see whether
your keyboard works in the blue menu. Then restart normally.

## The first try

At first, Touch ID is on the lock screen for a try, in memory only. After **Restart**,
or after holding the power button until the Mac is off, Windows has forgotten it. **Shut
down** is not enough, because Windows' fast startup keeps the memory of the last session.

Can you still sign in with your password? Then open **T1WinBridge** and choose **Not
now**, or close its window. That ends the try too.

## The Touch Bar stays dark

**While this program is installed**, it draws the keys itself. They go off after 75
seconds in which nobody used the Mac, and together with the screen. If the screen is off too,
wake it first with a key or the trackpad. If only the bar is dark, a touch on it or a key
press brings the keys back. If not, save your work and restart the Mac.

**After you removed it**, the Mac has to be shut down completely once. A restart is not
enough. Save your work, and let other people sign out of Windows. Then press Windows+R, type
this line, press Enter, and start the Mac again:

```
shutdown /s /t 0
```

If the Mac does not shut down, another person can still be signed in.

Does that not help either? Then a part of the change was left behind. Run Setup once more
and remove the program again. Was it **Fingerprint Sign-in for Boot Camp**? Then use
[its own Setup](https://github.com/MustafaSabur/T1WinBridge/releases/tag/v0.3.2), because
T1WinBridge cannot undo a change that the old version made.

**In Safe Mode** the Touch Bar has no keys while this program is installed, not even esc.
All other keys work.

If Windows does not find the camera either, it has lost contact with the T1, the chip
behind the sensor, the Touch Bar and the camera. The line above helps then too.

## The copy of Apple's T1 files

Setup copies them from the EFI partition to `C:\ProgramData\T1WinBridge.Backup`, with
checksums. Nothing here ever writes to that partition, or has a command that restores to
it. Uninstall deletes the copy only if the originals are still there. If it says that they are
not, keep the copy and get help before writing anything back.

/* Only pointer declarations from the Linux-only transport appear in
 * T1Bridge's public headers. Windows never allocates or dereferences these. */
#pragma once
struct usbdevfs_ctrltransfer;
struct usbdevfs_urb;

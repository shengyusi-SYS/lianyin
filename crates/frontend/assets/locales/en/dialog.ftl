# Dialogs, folder browser, network dialogs

# Buttons
button-connect = Connect
button-view = View
button-reject = Reject
button-accept = Accept
button-custom = Custom
button-bind = Bind
button-remove = Remove
button-configure = Configure
button-unbind = Unbind
button-withdraw = Withdraw
button-request = Request
button-unauthorize = Revoke
button-unblock = Unblock
button-block = Block
button-reset = Reset
button-manual-add = Add manually
button-fix-firewall = Fix firewall
button-check-update = Check for updates
button-clear = Clear
button-new-zone = New Zone
button-import = Import

# Folder browser
folder-browser-title = Select folder
folder-browser-title-file = Select file
folder-browser-title-cue = Choose a CUE sheet
folder-browser-cue-hint = The CUE sheet and its single FLAC file must be in the same folder.
folder-browser-no-cue = No CUE sheets in this folder
folder-browser-storage = Storage
folder-browser-root-home = Home folder
folder-browser-root-music = Music
folder-browser-root-downloads = Downloads
folder-browser-root-filesystem = File system root
folder-browser-root-app-music = App Music
folder-browser-root-internal = Internal storage
folder-browser-select-this = Select this folder
folder-browser-select-this-file = Select this file
folder-browser-selected-file = Selected: { $file }
folder-browser-parent = Parent folder
folder-browser-title-external = Choose directory
folder-browser-title-playlist = Choose playlist
folder-browser-select-external = Add selected directory
folder-browser-no-subdirectories = There are no subfolders here. You can choose this folder.
folder-browser-already-added = This folder is already in your music library.
folder-browser-empty = No matching files in this folder

# Direct-connect dialog
direct-dialog-title = Add device manually
direct-dialog-desc = Enter an IP address or domain to connect directly to a remote LianYin device
direct-dialog-address-label = Address
direct-dialog-address-placeholder = 192.168.1.5:42001 or music.example.com:12121
direct-dialog-format-hint = IP:port, domain:port or [IPv6]:port
direct-dialog-security = Security tip: When connecting to a new device, verify the PublicKey fingerprint on both ends
direct-dialog-connecting = Connecting...
direct-dialog-result-new-device = Connected to a new device
direct-dialog-result-new-device-hint = The device was added to the stranger list and can now request access or be bound
direct-dialog-result-merged = Address added to known device
direct-dialog-result-merged-hint = This device already exists and the direct address was merged into its address list
direct-dialog-result-already-exists = The device is already in the device list
direct-dialog-result-blocked = This device is blocked and its address cannot be added
direct-dialog-result-error = Connection failed

# Add device and QR pairing
pairing-add-device = Add device
pairing-mode-device-id = Device ID
pairing-target-label = Device ID, IP address, or hostname
pairing-target-placeholder = e.g. 192.168.1.5:12121
pairing-scan-entry-hint = Scan the other device’s LianYin QR code
pairing-address-help = Include the port. For IPv6, use [IPv6]:port.
find-device-action = Find
find-device-searching = Looking for the device…
find-device-invalid = Enter a valid device ID, IP address, or hostname.
find-device-local = This ID or address belongs to this device. Enter a different device.
find-device-network-unavailable = Turn on the network service, then try again.
find-device-not-found = Device not found. Check that it is online and verify what you entered.
find-device-cancelled = Search cancelled.
find-device-error = Couldn’t complete the search. Try again.
pairing-scan = Scan QR code
pairing-scan-invalid = Can’t use this QR code. Try scanning again.
pairing-scan-unavailable = Camera unavailable. You can add the device manually.
pairing-scan-permission = Allow camera access or add the device manually.
pairing-copy-target = Copy
pairing-copied-target = Copied
pairing-copy-error = Couldn’t copy.

# Pending requests
pending-bind-pair = Bind pairing
pending-waiting-pin = Waiting for peer PIN
settings-network-pending-waiting-access-response = Waiting for the other device to respond
settings-network-access-request-rate-limited = This request is temporarily limited. Try again later.
settings-network-access-request-busy = The other device cannot process the request right now. Try again later.
settings-network-access-request-conflict = This request is no longer current. Refresh the device and try again.
settings-network-access-request-forbidden = The other device does not accept this request.
pending-request-bind = Bind request
pending-verify-failed = Verification failed, no attempts remaining
pending-verify-error = Verification service error, please retry

# Permission dialog
permission-desc = Choose the device role and user relationship; recommended permissions will be computed automatically.
permission-device-role = This device's role
permission-relation = Peer relationship
permission-dialog-tab-basics = Basics
permission-dialog-tab-permissions = Permissions
permission-dialog-basics-name = Name
permission-dialog-basics-device-type = Platform
permission-dialog-basics-status = Status
permission-dialog-basics-endpoint = Endpoint
permission-dialog-basics-direct-addresses = Direct addresses
permission-dialog-basics-no-direct-address = No direct addresses
permission-dialog-basics-address-manual = Manual
permission-dialog-basics-address-auto = Auto
permission-dialog-basics-add-direct-address = Add direct address

# Rename dialog
rename-dialog-local-title = Rename client
rename-dialog-local-field = Client name
rename-dialog-local-placeholder = Enter a new client name
rename-dialog-remote-title = Rename note
rename-dialog-remote-field = Note name
rename-dialog-remote-placeholder = Enter a note for this device

# Pairing comparison
pairing-comparison-waiting-for-code = Preparing the comparison code…
pairing-comparison-instruction = Compare the pairing code on both devices
pairing-comparison-waiting-for-peer = Confirmed here. Waiting for the other device.
pairing-comparison-finishing = Finishing pairing…
pairing-comparison-confirm = Confirm match
pairing-binding = Pairing
pairing-comparison-continue = Continue pairing
pairing-comparison-cancel = Cancel pairing

# Pairing ended toasts
pairing-ended-unreachable = Can't reach the peer device. Check the network and try again.
pairing-ended-rejected = The peer rejected the pairing request.
pairing-ended-error = Pairing failed due to an internal error. Please try again.
pairing-ended-superseded = A pairing request is already pending. Finish it before starting another one.
pairing-progress-connecting = Connecting to the device…
pairing-progress-sending = Sending the pairing request…
pairing-progress-bound = Paired
pairing-progress-invalid-confirmation = The pairing confirmation did not match this request.
pairing-progress-confirmation-unknown = Pairing has not been confirmed yet.
pairing-progress-save-local = This device couldn’t save the pairing.
pairing-progress-activation-required = Activate this device to pair it.
pairing-progress-expired = This pairing request expired. Start a new pairing request.
pairing-progress-cancelled = Pairing cancelled.
pairing-progress-read-failed = Couldn’t complete this pairing action. Check the result and try again.
settings-network-pairing-request-rate-limited = Pairing requests are temporarily limited. Please try again later.

permission-dialog-address-remove-failed = Could not remove the address. Please try again.

remote-dialog-load-failed = Could not load the latest device details. Please try again.

# Player, zone popup, list headers

player-not-playing = Not playing
player-no-current-song = No song is playing
player-no-current-song-hint = Open the queue and choose a song to start.
player-paused = Paused
player-fallback-artist = V.A
player-lyrics-loading = Loading lyrics
player-lyrics-synced = Synced lyrics
player-lyrics-plain = Plain lyrics
player-lyrics-empty = No lyrics
player-lyrics-parse-failed = Lyrics could not be parsed
player-lyrics-permission-denied = No permission to read lyrics
player-lyrics-unsupported = This lyrics format is not supported
player-lyrics-unavailable = Lyrics unavailable
player-lyrics-retry = Retry
player-lyrics-resume-follow = Back to current lyric

zone-title = Zones
zone-devices = Devices
zone-configured-devices = Added
zone-active-participants = Active participants
zone-excluded-devices = Excluded devices
zone-default-label = Zone
zone-no-devices = No devices in this zone
zone-no-track = No track in this zone
zone-sync-out-of-sync = Out of sync
zone-sync-max-deviation = Max deviation { $ms } ms
zone-sync-frozen = Sync frozen
zone-output-teardown-unproven = Output shutdown could not be confirmed. Retry or restart the app.
zone-sync-stabilizing = Stabilizing
zone-sync-partial = Some devices are not participating in sync
zone-sync-holder-changed = Default route holder changed
device-occupied-other = Claimed by another playback endpoint
device-capability-mismatch = Capability mismatch
zone-sync-permission-revoked = Permission revoked
zone-sync-lease-expired = Lease expired
zone-sync-device-disabled = Device disabled
zone-sync-unavailable = Device unavailable

table-title = Title
table-artist = Artist
table-album = Album
table-duration = Duration
player-playing = Playing
player-overlay = Overlay
player-overlay-paused = Overlay paused
player-overlay-stop = Stop overlay
player-overlay-stop-failed = Couldn't stop the overlay. Try again.
player-like = Like
player-unlike = Unlike
player-like-loading = Loading like state
player-like-unavailable = Like unavailable
player-like-failed = Failed to update like state. Please try again

player-show-lyrics = Show lyrics
player-hide-lyrics = Hide lyrics

playback-source-timeout = Reading the audio source timed out.
playback-source-reason =
    { $reason ->
        [access] Access to the requested source was denied.
        [unavailable] The requested source resource is unavailable.
        [service] The source service failed.
        [timeout] { playback-source-timeout }
        [connection] Reading the source was interrupted by a connection failure.
        [decode] The source could not be decoded.
        [webpage] This link opens a webpage. Use the stream URL provided by the station.
       *[unknown] Playback could not continue from this source.
    }
playback-source-common-failed = { playback-source-reason }
playback-source-common-retry = { playback-source-reason } Press Play to retry.
playback-source-target-failed = Device { $target }: { playback-source-reason }

zone-clients-request-join = Join zone
zone-clients-details = Details
zone-clients-select-failed = Could not select this region.
zone-clients-select = Select zone
zone-clients-awaiting = Awaiting approval
zone-clients-preparing = Preparing output
zone-clients-joined = Joined
zone-clients-ended = Request ended
zone-clients-loading = Loading…
zone-clients-refresh = Refresh
zone-clients-unavailable = Unavailable
zone-clients-no-zones = No available zones
zone-clients-approve = Approve join
zone-clients-decline = Decline
zone-clients-incoming-request = Requested to join this zone
zone-clients-cancel = Cancel request
zone-clients-host = Hosted on
zone-clients-host-role = Host
zone-clients-output = Output
zone-clients-transport = Play and skip
zone-clients-volume = Adjust volume
zone-clients-seek = Seek
zone-clients-overlay = Overlay audio
zone-clients-queue-edit = Edit queue
zone-clients-remove = Remove member
zone-clients-view-only = View only
zone-clients-authorized = Allowed actions
zone-clients-leave = Leave zone
zone-clients-leave-confirmation = You’ll leave “{ $name }” and stop controlling it.
zone-clients-leave-failed = Couldn’t leave the zone. Try again.
zone-clients-operation-failed = The operation did not finish. Refresh its status before retrying.
zone-clients-using-zone = Playback zone
zone-clients-usage-empty = No known regions use this output
zone-clients-usage-loading = Checking joined regions…
zone-clients-usage-unavailable = Some usage information is unavailable
zone-clients-permissions = Permissions
zone-clients-allowed-actions = Allowed actions
zone-clients-set-view-only = View only
zone-clients-all-actions = Allow all
zone-clients-join-progress = Join progress
zone-clients-view-progress = View progress
zone-clients-back-to-details = Back to region details
zone-clients-client = Client
zone-clients-awaiting-host = Waiting for host approval
zone-clients-awaiting-client = Waiting for joining client approval
zone-clients-declined = Declined
zone-clients-cancelled = Cancelled
zone-clients-output-unavailable = Joined; output unavailable
zone-clients-joined-preparing = Joined; preparing output
zone-clients-removing = Removing member and output relationships…
zone-clients-relations-removed = Member and output relationships removed
zone-clients-output-stopping = Stopping this output
zone-clients-output-stop-unconfirmed = Output stop is not yet confirmed
zone-clients-upgrade-required = The other client does not support this region operation. Update it and try again.
zone-output-recovery-upgrade = Could not reconnect to { $device }. Update the client sharing this output and try again.
zone-clients-output-not-shared = Output provider has not joined this zone
zone-source-sharing-added = Added. Some tracks still need sharing.
zone-source-sharing-permission = “{ $host }” does not have access to this device’s music.
zone-source-sharing-content = { $count } tracks are not shared.
zone-source-sharing-open-permissions = Permissions
zone-source-sharing-open-libraries = Libraries
zone-source-sharing-open-musiclists = Collections

zone-clients-manage-permissions = Manage permissions

zone-clients-members = Clients

zone-clients-last-known = Output information unavailable
zone-clients-no-outputs = No outputs added
zone-clients-provided-output = Provides audio output
zone-clients-view-permissions = View permissions
zone-clients-permission-allowed = Allowed
zone-clients-permission-denied = Not allowed
zone-clients-remove-confirmation = This client will leave the region. Outputs that require membership will be removed.

zone-quick-local = Local
zone-quick-joined = Joined
zone-quick-preparing = Loading…

zone-output-remove = Remove
zone-output-level = Volume limit

player-collapse = Collapse player
player-expand = Expand player
player-previous = Previous track
player-play-pause = Play or pause
player-next = Next track
player-order = Sequential or shuffle
player-loop = Repeat mode
player-progress = Playback position
player-live-status = Live
player-queue = Play queue
player-region = Playback zone
player-volume = Volume
player-more = More
player-more-info = Track info
player-appearance = Control panel
player-effects = Scene effects
player-return-cover = Return to cover view
player-light-mode = Appearance
player-light-auto = Auto
player-light-light = Light
player-light-dark = Dark
player-word-lyrics = Word-by-word lyrics
player-translation = Translation
player-translation-auto = Auto
player-translation-off = Hide translation
player-translation-zh = Chinese
player-translation-hans = Simplified Chinese
player-translation-hant = Traditional Chinese
player-translation-en = English
player-translation-ja = Japanese
player-translation-ko = Korean
player-translation-und = Unlabeled
player-toolbar = Controls
player-toolbar-glass = Glass
player-toolbar-simple = Immersive
player-portrait-scale = Portrait scale
player-landscape-scale = Landscape scale
player-page-scale-reset = Reset to 100%
player-glass-parameters = Glass effect adjustment
player-glass-reset = Reset defaults
player-glass-thickness = Thickness
player-glass-distance = Refraction displacement
player-glass-dispersion = Dispersion
player-glass-ior = Refractive index
player-glass-fresnel = Edge reflection
player-glass-glare = Glare
player-glass-opacity = Opacity
player-glass-blur = Blur
player-glass-shared-blur = Shared blur (both bars)
player-effects-dynamic = Animated water
player-effects-adaptive = Adaptive effects frame rate
player-effects-adaptive-hint = Follow the global UI frame rate; turn off to use the value below.
player-effects-fps = Effects frame rate
player-effects-resolution = Effects resolution

player-queue-search = Search queue
player-queue-locate = Locate playing entry
player-queue-track-count = { $count ->
    [one] { $count } track
   *[other] { $count } tracks
    }
player-queue-manage = Manage queues
player-queue-save = Save as music list
player-queue-empty = Queue is empty
player-queue-preparing = Preparing…
player-queue-cancel = Cancel
player-queue-failed = Playback failed
player-queue-retry = Retry
player-queue-live = Live
player-queue-move = Move entry

player-toggle-mute = Mute or restore volume

zone-invite = Invite device
zone-invite-title = Zone invitation
zone-invite-device-menu = Invite to my zone
zone-invite-local = My zones
zone-invite-empty = No online devices available
zone-invite-send = Send invitation
zone-invite-join = Join
zone-invite-withdraw = Withdraw invitation
zone-invite-wait-peer = Waiting for { $peer } to accept the invitation
zone-invite-wait = Waiting for the device to accept
zone-invite-applied = This device has requested to join
zone-invite-pending = { $peer } invited me to “{ $zone }”
zone-invite-joining = Joining
zone-grant-initial = Initial permissions
zone-grant-play = Control playback
zone-grant-edit = Control playback and edit queue
zone-grant-custom = Custom
zone-collaboration = Zone collaboration
zone-auto-accept = Automatically accept zone invitations
zone-auto-approve = Automatically approve join requests
zone-invite-sent = Invitation progress
zone-invite-given = Permissions I granted
zone-invite-received = Permissions I received
zone-await-decision-receipt = Awaiting receipt
zone-resend-accept = Resend acceptance
zone-resend-decline = Resend decline
zone-invite-withdrawn = Invitation withdrawn
zone-invite-again = Invite again
zone-apply-again = Request again
zone-resend-invite = Resend invitation

audio-path-title = Audio path
audio-path-source = Source
audio-path-lossy = Lossy
audio-path-transcode = Lossy transcode
audio-path-transport = Transport
audio-path-raw = Original file
audio-path-decode = Original file decoding
audio-path-mixing = Mixing
audio-path-resample = Resampling
audio-path-channels = Channel conversion
audio-path-f32 = 32-bit float
audio-path-f64 = 64-bit float

receiver-title = Receive local audio
receiver-copy = Copy connection details
receiver-copied = Connection details copied
receiver-error = Could not update audio reception

transfer-playback = Transfer playback
transfer-to-this-zone = Transfer playback here
transfer-options = Options
transfer-mode = Action
transfer-move = Move
transfer-copy = Copy
transfer-queue = Queue
transfer-new = New
transfer-reuse = Reuse
transfer-replace = Replace
transfer-append = Append
transfer-append-to = Append to
transfer-quoted = “{ $name }”
transfer-source-pause = Pause source
transfer-source-keep = Keep source
transfer-confirm = Confirm move
transfer-confirm-copy = Confirm copy
transfer-move-to = Move to { $name }
transfer-copy-to = Copy to { $name }
transfer-moving = Moving…
transfer-copying = Copying…
transfer-idle = Idle
transfer-interrupt = Will interrupt “{ $name }”
transfer-unavailable = Unavailable · { $count }
transfer-no-output = No available output
transfer-no-play = Playback control not allowed
transfer-no-seek = Seeking not allowed
transfer-load-failed = The destination could not load the track. The source is unchanged.
transfer-read-failed = Could not read the destination queues.
transfer-unconfirmed = Playback is unconfirmed. The source is unchanged.
transfer-edit-unknown = Could not confirm the queue change. Check the destination zone.
transfer-changed = Playback or the destination changed. Check your selection.
transfer-pause-failed = Playback moved to “{ $name }”. Could not pause “{ $source }”.
transfer-select-failed = Playback transferred to “{ $name }”. The controlled zone did not change.
transfer-view = View zones
transfer-moved = Now playing in “{ $name }”
transfer-copied = Also playing in “{ $name }”
transfer-moved-paused = Moved to “{ $name }” · Paused
transfer-copied-paused = Copied to “{ $name }” · Paused

# Library, Home, Songs, Albums, Artists pages

# Generic loading / placeholders
loading = Loading...
library-detail-allsubtree-loading = Preparing full library playback...
library-detail-allsubtree-failed = Couldn't play the full library. Please try again
library-detail-remote-read-started = Requesting remote library...
library-detail-remote-read-progress = Loading remote library: {$loaded} / {$total} tracks
library-detail-remote-read-timeout = Remote library load timed out: {$loaded} / {$total} tracks
library-detail-remote-read-failed = Remote library load failed: {$reason}

# Navigation
app-name = LianYin
nav-home = Home
nav-songs = Music
nav-albums = Albums
nav-artists = Artists
nav-library = Library
nav-playlists = Queues
nav-musiclists = Collections
nav-settings = Settings
nav-queue = Queue
nav-connection = Link
music-index-songs = My Music
music-index-track-count = { $count ->
    [one] { $count } track
   *[other] { $count } tracks
    }
music-index-library-empty = No libraries yet
music-index-collections-empty = No playlists yet
music-index-collected-empty = No collected tracks yet
music-index-songs-empty = No tracks yet
music-index-update = Update available
music-index-preview-unavailable = Preview unavailable
connection-devices-and-outputs = Devices and outputs
connection-output-count = { $count ->
    [one] One output
   *[other] { $count } outputs
}
connection-network-unavailable = Network unavailable
connection-outputs-unavailable = Outputs unavailable
connection-devices = Devices
connection-back = Back to Connection
connection-regions = Playback regions
connection-outputs = Audio outputs
connection-add-device = Add device
connection-device-list = Device list
connection-pending = Pending
connection-pending-total = Pending { $count }
connection-pending-pairing = Pairing request
connection-pending-access = Access request
connection-pending-activation = Activation assistance request
connection-pending-device-count = { $count } device requests
connection-pending-devices = Device requests
connection-pending-count = { $count } requests
connection-pending-zone-join = { $peer } wants to join “{ $zone }”
connection-pending-provider-join = Output request for { $zone }
connection-pending-output-claims = Output claim requests
connection-system-output = System default output
connection-no-output = No outputs added
connection-paired-device-count = { $count } paired
connection-device-pairing-pending = { $name } · Pairing pending
connection-current-region = Current region
connection-no-current-region = No playback region selected
connection-view-only = View only
connection-zone-unavailable = Region device offline
connection-zone-details = Region details
connection-zone-more = More region actions
connection-zone-select-here = Switch to this region
connection-output-view = View
connection-zone-local-host = Runs on this device
connection-zone-host = Running client
connection-switch-zone = Switch region
connection-zone-selected = Selected
connection-region-name = Region name
connection-region-name-required = Enter a region name
connection-create-region = Create playback region
connection-create-sync = Playback mode · Synchronized
connection-region-placeholder = For example, Living room
connection-create-submit = Create region
connection-create-submit-with-outputs = Create and add outputs
connection-create-outputs-optional = Can be added later
connection-create-outputs-selected = { $count } selected
connection-create-outputs-empty = No outputs available. You can still create the region.
connection-create-outputs-unavailable = Could not load outputs. You can still create the region.
connection-create-outputs-progress = Selected outputs
connection-create-continue-later = Continue later
connection-create-failed = Could not create the region. Try again.
connection-setup-finish = Done
connection-setup-back = Back to choices
connection-sync-setup = Set up synchronized playback
connection-create-for-output = Add outputs to a new region
connection-join-for-control = Join an existing region
nav-search-placeholder = Search songs, artists, albums (pinyin / initials supported)

status-online = Online
status-offline = Offline

# Home
home-title = Home
home-shortcuts = Shortcuts
home-shortcut-pair = Pair devices
home-shortcut-add = Add music
home-action-activate = Sign in and activate
home-albums-next = More albums
home-view-album = View album
home-album-preview-close = Close album preview
home-album-preview-count = { $count ->
    [one] 1 track
   *[other] { $count } tracks
}
home-album-preview-more = Load more tracks
home-albums-retry = Retry loading albums
home-albums-load-failed = Could not load albums
home-section-remote-clients = Remote Clients
home-section-recent = Recently Played
home-section-library = Library
home-section-musiclists = Collections
home-action-pair = Pair a remote client
home-action-add-library = Add a library
home-action-import-musiclist = Import a collection
home-more-manage = Manage →
home-more-view-all = View all →
home-empty-no-recent = No playback history
home-empty-no-recent-hint = Played music will appear here
home-empty-no-libraries = No libraries added yet
home-empty-no-libraries-hint = Go to the Library page to add a local music folder
home-empty-no-clients = No remote clients connected
home-empty-no-clients-hint = Add and manage remote clients in Settings → Network
home-clients-load-failed-title = Remote clients could not load
home-clients-load-failed-desc = Retry this section after the network is available.
home-clients-load-retry = Retry

# Library list page
library-title = Library
library-refresh = Scan
library-add = Add
library-add-failed = Couldn't add music library: {$reason}
library-scan-summary-started = Started scanning {$count} root libraries
library-scan-summary-skipped-busy = Skipped {$count} busy root libraries
library-scan-summary-partial = Started scanning {$accepted} root libraries and skipped {$skipped} busy roots
library-scrape-error = Scrape error: {$reason}
library-stat-libraries = Libraries
library-stat-folders = Folders
library-stat-songs = Songs
library-stat-shared = Shared
library-settings-filter-duplicates = Filter duplicates by library order
library-settings-auto-download = Auto-download remote tracks to main library when saved
library-tab-local = Local
library-tab-favorites = Subscriptions
library-tab-live = Radio & live
library-location-local = This device
library-location-shared = Remote sharing
library-shared-devices-empty = Nothing shared yet
library-device-offline = Device offline
library-browse = Browse
library-section-local = Folders and media libraries
library-section-favorites = Subscribed libraries
library-section-shared = Shared libraries
library-shared-device-unavailable = This shared device is unavailable
library-location-count = { $count ->
    [one] 1 library
   *[other] { $count } libraries
    }
library-live-count = { $count ->
    [one] 1 stream
   *[other] { $count } streams
    }
library-device-count = { $count ->
    [one] 1 device
   *[other] { $count } devices
    }
library-favorites-empty-title = No subscriptions yet
library-favorites-empty-hint = Subscribe from a remote library’s details.
library-empty-title = No libraries added yet
library-default-path = Internal path
music-song-unavailable = This track is unavailable
music-song-read-failed = Could not load track information
music-song-quality = Quality

# Library detail
library-detail-no-context = No library context provided
library-detail-load-failed = Load failed
library-detail-back = Back
library-detail-info = Library details
library-detail-tracks = Tracks
library-detail-play-current = Play current folder
library-detail-empty-folder = This folder is empty
library-actions-title = Library actions
library-root-stat-total = All songs
library-root-stat-direct = This folder
library-root-stat-completed = Information read
library-root-stat-failed = Read failed
library-delete-title = Remove library
library-delete-confirm = Remove the library "{ $name }"? Original files, favorites, collections and queues will be kept.
library-delete-confirm-busy = Remove the library "{ $name }"? Its scan or update will end. Original files, favorites, collections and queues will be kept.
library-remove-action = Remove
library-remove-root-busy = The library is being scanned or scraped. Try again after it finishes.

# Remote library empty state
library-remote-empty = { $name } has no shared libraries

# Fallback placeholders
library-unknown-album = Unknown Album
library-unknown-artist = Unknown Artist

# Songs
songs-filter = Filter by track, artist or album
songs-title = All Music
songs-empty-title = No music yet
songs-empty-hint = There are no tracks to show in the current library

# Albums
albums-title = Albums
albums-empty-title = No albums yet
albums-empty-hint = There are no albums to show in the current library
album-detail-no-description = No album description
album-detail-play-all = Play all
album-detail-shuffle = Shuffle
album-detail-all-songs = All songs

# Artists
artists-title = Artists
artists-empty-title = No artists yet
artists-empty-hint = There are no artists to show in the current library
artist-detail-no-description = No artist description
artist-detail-play-all = Play all
artist-detail-shuffle = Shuffle
artist-detail-all-songs = All songs

library-default-name = Main library


catalog-primary-release = Primary release
catalog-participation-release = Appears on
catalog-known-release-positions = { $known } known track positions / { $expected } expected


catalog-window-load-failed = Unable to load catalog items. Please try again.

# External source connection and repair
external-source-add = Add library
library-import-cue = Split CUE tracks
library-import-cue-hint = Save individual tracks from a FLAC image and keep the original.
library-import-cue-confirm = Import to main library
library-cue-view = View main library
library-cue-manage = Manage library
library-cue-scan-busy = Tracks saved. The main library is already scanning.
library-cue-importing = Splitting tracks…
library-cue-imported = Tracks saved to the main library
library-cue-reused = These tracks are already in the main library
library-cue-rescan = Tracks saved. Rescan the main library.
library-cue-invalid = Could not split tracks. Check that the CUE sheet references a single FLAC in the same folder.
library-cue-main-unavailable = Main library unavailable
library-cue-conflict = Some tracks are missing. Existing files were left unchanged.
library-cue-failed = Could not split tracks. Check the source and available space in the main library.
external-source-folder = Local folder
external-source-network-folder = Network folder
external-source-directory = Folder
library-resource-location = Resource location
library-resource-location-local = Local
library-location-network = Network
library-initial-scan-failed = Library added. The first scan could not start. Scan again.
external-source-navidrome = Navidrome
external-source-webdav = WebDAV
external-source-auth = Update connection password
external-source-password = Password
external-source-name = Display name
external-source-name-hint = Defaults to the server name
external-source-optional = Optional
external-source-url = Server URL
external-source-username = Username
external-source-check = Check connection
external-source-save = Save
external-source-connect = Add source
external-source-bound = Added
external-source-all = All music libraries
external-source-all-hint = Combine into one library named after the connection
external-source-ready = Connected
external-source-saved = Credentials saved.
external-source-failed = Request failed
external-source-scope-selected = Music folder selected.

external-source-error-authentication = Authentication failed
external-source-error-forbidden = Access denied
external-source-error-missing = Service or directory not found
external-source-error-address = Invalid address
external-source-error-timeout = Connection or read timed out
external-source-error-connection = Connection failed
external-source-error-network = Transfer failed
external-source-error-webdav = Invalid WebDAV response
external-source-error-navidrome = Invalid Navidrome response
external-source-error-redirect = Address redirected (HTTP { $status })
external-source-error-http = Request failed (HTTP { $status })
external-source-connect-select = Connect and choose
external-source-new-connection = Connect source
external-source-new-webdav = Connect WebDAV
external-source-new-navidrome = Connect Navidrome
external-source-select-library = Choose music library
external-source-add-selected = Add selected library
external-source-error-in-use = This source is used by a music library
library-basic-mode = Quick scan
library-basic-mode-hint = Read song titles and covers first.
library-auto-watch = Update automatically
library-scan-settings-error = Couldn't update library settings. Please try again.

library-watch-error = Watching unavailable; rescan manually
library-auto-watch-hint = Update when the folder changes.
library-external-auto-update = Update automatically
library-external-auto-update-hint = Check for changes on startup.
library-update-action = Update library
library-update-failed = Couldn't update this library. Please try again.
library-share-title = Share library
library-remove-library = Remove library…
external-source-select = Choose
external-source-connected = Connected sources
external-source-remove-connection = Remove connection
external-source-connect-folder = Connect & choose folder
external-source-connect-library = Connect & choose library
library-card-songs = songs
library-card-folders = folders
library-card-scanning = Scanning…
library-card-details = Details for {$name}

# Artist cards include all releases visible in their detail scope.
catalog-album-count = { $count ->
    [one] { $count } album
   *[other] { $count } albums
    }
library-dialog-shared = Shared library
library-dialog-subscribed = Subscribed
library-dialog-local-metadata = Local metadata
library-dialog-rescan = Scan again
library-dialog-unsubscribe = Unsubscribe
library-dialog-share-local = Share from this device
library-dialog-load-failed = Could not load this library
library-dialog-retry = Retry

library-detail-unavailable = This library is currently unavailable

# iOS system file handoff
ios-import-files = Import audio files
ios-import-copy-hint = Files are copied into App Music and use phone storage. Later changes to the originals will not be copied.
ios-import-success = Imported { $count } files. Scanning now.
ios-import-partial = Imported { $count } files; { $failed } could not be read. Scanning the imported files.
ios-import-scan-pending = { $failed ->
    [0] Imported { $count } files, but scanning did not start. Scan the App Music library again later.
   *[other] Imported { $count } files; { $failed } could not be read. Scanning did not start. Scan the App Music library again later.
    }
ios-import-register-failed = { $failed ->
    [0] Copied { $count } files, but the library could not be added. Add the App Music folder and scan it.
   *[other] Copied { $count } files; { $failed } could not be read. The library could not be added. Add the App Music folder and scan it.
    }
ios-import-failed = Could not import files. Select readable audio files and try again.

library-dialog-clean-data = Clean up data
library-scan-stop = Stop scan
library-scan-stopping = Stopping…
library-scan-stopped-processing = Scan stopped · Processing metadata
library-scan-stopped-rescan = Scan stopped · Scan again
library-scan-status-retry = Reload scan status
library-scan-status-failed = Could not read scan status. Try again.
library-scan-failed = Scan failed · Scan again
catalog-update-stopping = Stopping update…

catalog-artist-count = { $count ->
    [one] { $count } artist
   *[other] { $count } artists
}

connection-switch-action = Switch

audio-cache-empty = No complete cached files
audio-cache-clear = Clear this cached file
audio-cache-previous = Previous page
audio-cache-next = Next page
audio-cache-count = { $count ->
    [one] { $count } file
   *[other] { $count } files
}

catalog-position-title = Versions and sources
catalog-position-disc = Disc
catalog-position-track = Track
catalog-position-merge = Merge into…
catalog-position-split = Split
catalog-position-choose = Choose a merge target
catalog-position-merge-title = Merge versions
catalog-position-split-title = Split version
catalog-position-query = Title, artist or album
catalog-position-no-target = No other matching tracks
catalog-position-prev = Previous
catalog-position-next = Next
catalog-position-confirm-merge = Confirm merge
catalog-position-confirm-split = Split version
catalog-position-stale = Versions changed. Choose again.
catalog-position-updated = Local versions updated
catalog-position-failed = Could not complete the action. Please try again.

audio-cache-empty-hint = Fully cached network audio appears here.
external-source-servers = Connect to a server
external-source-folder-hint = Music on this device or an external drive
external-source-network-folder-hint = A NAS or MusicFS folder already mounted on this device
external-source-webdav-hint = Browse folders on the server
external-source-navidrome-hint = Add all libraries or choose one
external-source-invalid-address = Enter a server address starting with http:// or https://.
external-source-local-destination = The new library will be added to this device.
external-source-connecting = Connecting…
home-retry-play = Retry playback
home-pause = Pause
home-resume = Resume
home-play = Play
home-interrupted = Source interrupted
home-connect = Connect device
home-welcome = Start with your music
home-my-music = My music

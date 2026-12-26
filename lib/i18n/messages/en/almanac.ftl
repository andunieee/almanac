## Everywhere

save = Save
cancel = Cancel
rename = Rename
remove = Remove…
add = Add
stop = Stop
open = Open
back = ‹ Back
settings = Settings
name = Name
pick-one = Pick one
reading = Reading…
no-ledger = There's no ledger.
this-device = this device
this-device-title = This device
device-id = This device's id:
model-working = The model is on it…
stopped-halfway = It stopped halfway.
stopped-opening = It stopped while opening.
cannot-open-app = Couldn't open the app: { $why }
date-format = yyyy-mm-dd
month-format = yyyy-mm

## Language

language = Language
language-device = Same as the device

## Tabs

tab-views = Views
tab-entries = Entries
tab-state = State
tab-reports = Reports
tab-ask = Ask
tab-peers = Peers

## The ledger's view

no-ledger-open = No ledger open.
no-ledger-yet = There's no ledger yet: get one from a peer, or found one in the admin app.
halted = It's halted at the entry of { $when }, and shows its state from right before it, until that entry changes or the ledger does: { $why }
manage-ledgers = Manage ledgers
no-ledger-name = No ledger

## Joining

join-a-ledger = Join a ledger
joining-a-ledger = Joining a ledger
joining = Joining…
not-now = Not now
back-not-now = ‹ Not now
nothing-to-paste = There's nothing to paste.
join-help = A ledger's leaders and admins make invites to it, each used once. Scan one, or paste it, and this device becomes a member and gets the ledger.
invite = Invite
paste-instead = Paste or type it instead
join = Join
paste = Paste
scan-code = Scan code
opened-invite = You opened an invite to a ledger.
opened-invite-help = Join it if you know who made the invite. This device becomes a member, and gets the ledger, its entries and its views.
opening-camera = Opening the camera…
not-an-invite = That isn't an invite.
own-invite = That's this device's own invite.
already-here = That ledger is here already.

## Asking a model

ask-no-model = Asking needs a model, and this ledger's leader lends none: they lend models for inference in the admin app.
ask-you = You
ask-model = Model
ask-failed = Failed
ask-first = Ask about the ledger: "How much did we spend each month?"
ask-more = Ask something else, or about its answer
ask = Ask
ask-new = New conversation
ask-length = Say something, not too long.
ask-busy = Still answering the last message.
no-model-ask = This ledger's leader lends no model to ask.

## Dictation

dictate-hint = Say or type what to enter: "12.50 for lunch, paid by Ana"
speak = Speak
fill-in = Fill in
add-it = Add it
listening = Listening…
hearing = Turning it into text…
dictate-nothing = Say what to put in first.
no-model-dictation = This ledger's leader lends no model for dictation.
no-model-speech = This ledger's leader lends no model for speech.
no-speech-recognition = There's no speech recognition here: type it.
no-speech-recognition-device = This device has no speech recognition.
nothing-heard = Nothing was heard.
microphone-denied = Dictation needs the microphone. Allow it in the app's settings.
microphone-failed = The microphone can't be used: { $why }
microphone-format = The microphone gives samples as { $format }, which can't be read.
no-microphone = There's no microphone.
cannot-record = Couldn't record: { $why }
recording-stopped = The recording stopped.
recording-unreadable = The recording can't be read: { $why }
speech-network = Speech recognition needs the network, which isn't there.
speech-busy = Speech recognition is busy: try again.
speech-failed = Speech recognition failed ({ $code }).

## The camera

camera-failed = The camera couldn't be opened.
no-camera = This device has no camera to scan with.
camera-denied = Scanning needs the camera. Allow it in the app's settings.

## Entries

per-page-range = How many per page? From 1 to 1000.
previous = ‹ Previous
page = Page { $number }
next = Next ›
no-entries = No entries match.
kinds = Kinds
kinds-any = any
kinds-example = any, or e.g. { $example }
from-day = From
to-day = To
per-page = Per page
find = Find
newest-first = Newest first
oldest-first = Oldest first
hide-deleted = Hide deleted
show-deleted = Show deleted
filters = Filters
deleted = deleted
save-version = Save as a new version
edit = Edit
delete = Delete
history = History
hide-history = Hide history
by-author = by { $author }
kind = Kind
values-json = Values (JSON)
version = v{ $number }: { $what }
version-current = v{ $number }: { $what } (current)
version-origin = by { $author }, published { $published }, from { $from }, stored { $stored }
revert = Revert to this
invalid-json = The values aren't valid JSON: { $why }
empty-kind = The kind can't be empty.
not-a-version = That's not a version.
not-an-entry = That's not an entry.
not-a-date = { $date } isn't a date like 2026-12-31.

## The state

path = Path
path-hint = the whole state, or e.g. months.2026-12
read = Read
open-all = Open all
close-all = Close all
nothing-there = Nothing there.

## Ledgers

ledgers = Ledgers
no-ledgers = No ledgers yet: join one with an invite, or found one in the admin app.
ledger = Ledger
done = Done
remove-ledger = Remove
keep = Keep
members = Members
update-state = Update state module…
modules = Modules
name-admin = { $name } (admin)
name-open = { $name } (open)
led-by = Led by { $leaders }.
led-by-you-lead = Led by { $leaders }. This device is one of its leaders.
led-by-you-admin = Led by { $leaders }. This device is an admin of it: it adds and takes out members.
no-other-members = No other members.
members-list = Members: { $members }
no-view = No view
views-list = Views: { $views }
reports-list = reports: { $reports }
schema-short = schema
model-used = Model: { $model }
state-module = state module { $module }
rule = rule: { $rule }
config-version = { $ledger } · config { $version }
remove-question = Remove { $ledger } and its entries from this device?
replace = Replace…
take-out = Take out
view-named = View { $name }
report-named = Report { $name }
schema = Schema
add-view = Add a view…
add-report = Add a report…
add-schema = Add a schema…
view-name = The view's name
report-name = The report's name
role-leader = leader
role-admin = admin
role-member = member
make-leader = Make a leader
make-admin = Make an admin
make-member = Make a member
import-module = Import a module
wasm-module = WebAssembly module
updated-rejected = { $count ->
    [one] Updated, but one of the entries isn't in effect under it.
   *[other] Updated, but { $count } of the entries aren't in effect under it.
}
empty-name = The name can't be empty.
needs-name = It needs a name.
cannot-run = Couldn't run it: { $why }
cannot-save-name = Couldn't save the name: { $why }
model-gone = The ledger doesn't lend that model anymore.
not-a-role = That isn't a role.
only-members-roles = Only a member has a role.
only-leaders-name = Only a leader of a ledger it's a member of names it.
not-a-ledger = That's not a ledger.
ledger-gone = That ledger isn't here anymore.
not-allowed = Not allowed: { $why }

## Peers

vpn = A VPN carries this device's traffic, so peers on the local network can't find it, nor it them. Let Almanac bypass the VPN (e.g. exclude it in the VPN app) to find them; peers are still reached over the internet.
around = Around
peers = Peers
none-yet = None yet.
sync-now = Sync now
what-happened = What happened
invite-device = Invite a device
invite-device-help = The device that reads it becomes a member. Each invite is used once.
copy = Copy
new-invite = New invite
make-invite = Make an invite
has = Has { $ledgers }
has-and-more = Has { $ledgers } and { $others } more
has-others = { $others ->
    [one] Has a ledger this device doesn't
   *[other] Has { $others } ledgers this device doesn't
}
has-none = Has no ledgers
on-local-network = On the local network
on-bluetooth = On Bluetooth
on-both = On the local network and Bluetooth
block = Block
unblock = Unblock
forget = Forget
calls-itself = Calls itself { $name }
member-of = Member of { $ledgers }
not-member = Not a member of this ledger
last-synced = Last synced { $when }
unreachable = Unreachable: { $why }
shares = Shares { $ledger } ({ $size } KiB) with this device
get-it = Get it
name-for-all = Name, for every member
blocked = Blocked
connected = Connected
connected-direct = Connected (direct)
connected-relay = Connected (relay)
connected-bluetooth = Connected (bluetooth)
not-connected = Not connected
connected-before = Connected to this device before
not-a-peer = That's not a peer.
node-gone = The sync node is gone.

## Reports

no-reports = This ledger has no reports: its leader writes them, in the admin app.
opened-address = Opened { $address }
share = Share
making = Making it…
optional = { $name } (optional)
nothing-to-pick = There's nothing to pick from yet.
a-number = A number
cannot-open-browser = Couldn't open the browser ({ $why }): open { $address }
no-share-menu = There's no share menu here.
no-such-report = There's no report called { $name }.
cannot-serve = Couldn't serve { $ledger }'s reports at port { $port }: { $why }
report-failed = This report failed: { $why }
served-none = It has no reports.

## Picking from many

to-pick-from = { $count } to pick from
some-of = { $count } of { $total }
type-to-find = Type to find one

## What the app is doing

opening-compiling = Opening { $ledger }: compiling its programs…
opening-applying = Opening { $ledger }: running its entries through its state module…
opening-view = Starting its view, and syncing…
asking-in = Asking { $peer } to let this device in…
joined-getting = Joined { $ledger }: getting its entries from { $peer }…
cannot-get = Couldn't get { $ledger }: { $why }
getting = Getting { $ledger }'s entries from { $peer }: { $count } so far…
applying = Running { $ledger }'s { $count } entries through its state module…
got-log = Got { $ledger }'s log from { $peer }: syncing the rest…
cannot-start = Couldn't start: { $why }
view-none = This ledger has no view.
view-unknown = The ledger has no view called { $view }.
view-failed = Couldn't start the view: { $why }
view-keeps-crashing = The view keeps crashing: { $why }
view-restarted = The view crashed and was restarted: { $why }

## Times

time-around = { $day }, around { $hour }h
time-hours = { $day }, { $from }–{ $to }h
time-week = the week of { $day }
time-month = { $month } { $year }

# Getting started with Pathweft on Android

Pathweft is a network made of the devices around you. It connects them over Bluetooth, Wi-Fi, the phones in between and the internet, without an account or a central server of ours. The built-in chat is the first thing that runs on it. Nearby, you need no internet connection. This page takes you and a friend from the download to your first message in about ten minutes. Sit next to each other for it.

> **Early version.** Messages are encrypted from your phone to the other person's phone, but no outside expert has reviewed Pathweft yet. Do not use it for anything that would hurt you if someone read it or if it got lost.

## What you need

- Two or more phones with **Android 12 or later**. Android 10 or 11 may work if someone nearby has a newer phone, but nobody has tested that yet.
- Bluetooth. Google Play services are not needed.

## 1. Install

There are two ways to get the same app:

- **From Google Play**, if you got an invitation: open the link, accept the invitation, and install Pathweft. Updates come by themselves.
- **From GitHub**, without Google Play: download the `.apk` file from the [releases](https://github.com/amanverasia/pathweft/releases), open it, and allow the installation when Android asks. It does not update itself: come back for the next version and install it over the old one.

Never uninstall Pathweft to update it. That deletes your identity, contacts and messages, and there is no backup.

## 2. Turn it on

1. Open **Pathweft**. Read the note and tap **I agree**. A short guide opens. Tap **Skip** to follow these steps. You can open it again in **Settings → Show the guide**.
2. Turn on the switch at the top. Android asks up to three questions: about local connections, notifications and **Nearby devices**. Allow all of them. Pathweft does not use your location.
3. Check that the line below the name says **On since …** and that Bluetooth says **Looking for devices nearby**. If your phone's Bluetooth is off, tap **Turn on Bluetooth**.

Pathweft now also works while you use other apps. Android shows a notification as long as it runs. It starts again by itself after the phone restarts, after an update and after Android closed it to free memory, until you turn the switch off (or tap **Stop** in the notification). If it should not come back after the phone restarts, turn off **Start by itself** in **Settings**. After a restart this happens once you have unlocked the phone. If Android does not let it start, a quiet notification says that Pathweft is off. Tap it to open Pathweft, which starts again. If you stopped Pathweft with Android's **Force stop**, open the app once.

## 3. Add each other

*Is the other person far away? See [Far apart](#far-apart-over-the-internet) instead.*

**Both of you must add the other.** Otherwise messages go in one direction only.

1. On the first phone, open **Add a person** on Network. **My code** opens first. The first time, type the name your friends should see. A QR code appears.
2. On the second phone, open **Add a person**, tap **Scan**, and point the camera at the code.
3. Choose what to call this person and tap **Add contact**.
4. Swap phones and do the same the other way around.

Did you get a card some other way, for example by mail? Then first compare the 30-digit code with the person, in person or in a call. If any digit differs, do not add the contact.

A moment later, each of you sees the other below **Bluetooth**, with the word **Direct**. Somebody who is out of reach is under **No path right now**. Tap a person to open their page: how your messages reach them, and their safety code. Compare the code when you meet; if you both see the same digits, you are really writing to each other.

## 4. Send a message

1. Tap the speech bubble next to the person on the Network screen, or open **Chats** at the bottom and tap the chat (**New chat** starts one).
2. Below the name you see whether there is a path to the person now ("Direct", "2 hops"), or "Looking…" while Pathweft looks for them.
3. Write something and tap **Send**. Below your message you see what happened to it:
   - **on its way:** it went out and the other phone has not confirmed it yet.
   - **waiting:** there is no path yet. It stays on your phone and goes out by itself.
   - **delivered:** it is on the other phone. That does not mean the person has read it.
   - **not confirmed** or **not delivered:** its 7 days ended without a confirmation. Pathweft no longer sends it.
4. Tap your message to see when it was first sent, over what, and when the other phone confirmed it.
5. Hold a message to reply to it, react to it, copy it or report it. Replies with a quote and reactions work in chats with one person; for reactions both phones need version 0.3.25 or later.

To find an old message, tap **Search** in **Chats**. The search stays on your phone.

In **Chats** a dot before each name shows who is in reach: filled, or an empty ring without a path. Is your friend out of reach? Leave Pathweft running. The message waits for up to 7 days and is sent when your phones meet again. Up to 16 messages can wait for one person. **Delete chat** is behind the three dots at the top right of a chat.

## Around you: Nearby

**Nearby** is the first row in **Chats**: a public channel for short notes to the people around you, over Bluetooth and local Wi-Fi, never over the internet. Before your first note you pick a name just for Nearby and agree to its rules.

- **It is public.** Anyone around you with Pathweft can read and copy your notes, and you cannot take them back. Phones drop notes after 6 hours.
- **Block or report:** tap or hold a note. A block holds until that person's daily key changes. A report opens an e-mail to us; nothing goes out until you send it.
- **Turn it off** in **Settings → Nearby**. This also deletes the saved notes from your phone.

## Send a page

A page is a small website without scripts that you send in a chat, to a person or a group, or publish for your contacts. **Both people need 0.3.38 for pages, publishing for contacts and opening a contact's pages.**

1. Open the chat (or group chat) and tap the **+** button beside the message field, then **Page**.
2. On **Make a page**, use **Write a page** (Title, the Name shown on it, Colour, Text, and **Add a picture**) or **Use HTML** (paste HTML into **Paste the HTML here**, or **Pick an HTML file**). The largest page is 64 KB.
3. Tap **Preview** to see it, then **Send**. To change a page you made, open it, tap the three dots at the top right, and choose **New version**; **Save as new version** sends it to everyone you sent the page to.

Under your own page in the chat you see whether it was delivered: **delivered**, **delivered to 1 of 2** in a group, **sending**, a line that it is waiting for the other phone, or **waits until you are near each other**. Nearby it goes from phone to phone. With Internet on and a contact far away, it goes through our encrypted store for up to 7 days, like a photo; in a group, each member who can be reached gets a copy.

A page opens in Pathweft without internet, in a locked viewer: scripts do not run, nothing leaves your phone, and pictures and styles from other addresses are not loaded. A web link is not opened by itself: Pathweft asks **Open this address in your browser?** first (**Open** or **Cancel**).

The three dots at the top right of the viewer have:

- **Your own page:** **Pass on** (send it to another contact or group), **New version**, and **Take down**. **Take down** asks **Take down this page?** and removes the page from the phones you sent it to where possible; a notice stays: **Taken down by its author**.
- **Someone else's page:** **Report** (shows what is sent and opens your mail app), **Block** (this author's pages, or the person), **Pass on**, and **Delete** (this phone only).

In **Settings → Pages** you see the space pages use, **Delete all pages**, and **Blocked page authors** with **Unblock**.

### Publish a page for your contacts

1. Open **Settings → Pages** and tap **Make a page** (or open a chat, tap **+**, **Page**, and turn on **Also publish for all my contacts**). On **Make a page**, write the page with **Write a page** or **Use HTML**, then tap **Preview**, then **Publish**. From a chat the button says **Send**; with the switch on, it is sent and published for your contacts.
2. Every contact you have not blocked can open it from your name, also people you add later. On your own page the three dots also offer **Publish for my contacts** and **Stop publishing**. **Stop publishing** asks **Stop publishing this page?**; copies your contacts only got that way are removed when their phones next hear from yours, while copies you sent in chats stay.
3. **Your pages** at the top of **Settings → Pages** shows what you published, with **For all contacts**, **Only in chats** or **Taken down**; tap a page to open it. You can publish at most 8 pages at a time. **New version** and **Take down** work as before; a new version of a published page stays published.

### Open a contact's pages

Tap the person on **Network**, then **Pages** (it shows **1 page**, a count, or **No pages for contacts** when their phone has told yours). **Pages by <name>** lists their published pages. A page opens from your phone's copy, or asks their phone for the newest version; the top line shows **newest as of** a time. If their phone does not answer you see **Ask again** and the time of the last answer. If the row says **not on this phone yet** or **new version**, tap it to load it.

Phones load contacts' pages ahead of time when you are near each other or both on Wi-Fi, never over mobile data, so a published page can open even while its author's phone is off. This loading ahead is being tested on virtual phones now.

## Far apart: over the internet

Internet is on once you have agreed to the terms. When there is no path nearby, it carries your sealed messages through free public relays. The relays cannot read them, but they see your IP address and when you send or check for messages. You can turn it off in **Settings → Internet**.

- **People you added in person:** there is nothing to do. If you both have Internet on, your phones set it up by themselves when they meet.
- **Someone far away:** tap **Add a person**, then **We’re far apart**, and send the invite link to that one person. It works once and for 24 hours. They open the link on their phone, or tap **Add a person**, then **I got an invite**, and paste it. Compare the safety code with each other in a call before you connect.

## 5. Make a group

1. First, everyone adds everyone else as a contact (step 3).
2. Tap **Chats**, then **New group** below your chats, and give it a name.
3. Tap **Invite a person**. You can invite up to four people while their invitations wait, and invite more as they answer. Keep your phone close to each of theirs: nearby, an invitation goes only straight from one phone to the other, not through other devices. If you are connected over the internet, it can also go through the relays, which takes longer.
   A group can have up to 25 people nearby. Over the internet, groups of up to 8 work.
4. The other person sees **1 group invitation waits for you** in **Chats** and on the Network screen, taps **Review**, then **Accept**.
5. Wait on the group's page until each person is listed as a member. It updates by itself, and lists the invitations that still wait.
6. Tap **Open chat**. In a group, tap your message to see who has it.

A member who was away gets the missed messages from any other member they meet, even if the author is not there. To get to a group's page from its chat, tap the three dots at the top right, then **Group details**. **Leave group** is at the end of that page. An admin removes someone with the three dots on their row; the same dots let you block someone who is not your contact.

## Good to know

- **What this test version sends us.** Test versions send the team sealed technical diagnostics, never your messages, names, contacts, keys or location. See the [privacy policy](https://pathweft.com/privacy).
- **Phones pass messages on.** A phone between two others can carry their messages, but it cannot read them. That is how you reach someone who is too far away. Every phone with Pathweft does this; the Network page shows how many packets yours has passed on.
- **Flight mode and Bluetooth.** If you switch Bluetooth off, Pathweft waits. It goes on by itself when you switch it on again.
- **There is no backup.** Your identity, contacts and messages exist only on your phone. If you uninstall Pathweft or lose the phone, they are gone, and your friends have to add you again.
- **Blocking, reporting and deleting.** Open the person's page (tap them on the Network screen) and tap **Block** at the end. Their messages no longer reach you, and Pathweft does not tell them. **Report** and **Delete contact** are behind the three dots at the top right; deleting removes your chat with them, they are not told, and you can add them again from their card. To report one message, hold it. **Settings → Blocked people** lists everyone you blocked; you can unblock them there.
- **Other apps.** When another app asks to use your Pathweft network, **Apps** at the bottom shows a number. Tap **Review**, tick the people it may reach and tap **Allow**, or **Refuse**. Under **Apps** you can change it later or end its access.
- **What others can notice.** Someone nearby can tell that a Pathweft phone is there, but not read what you write.

## If it does not work

1. Check on **both** phones that the switch is on and that the Bluetooth row shows no problem.
2. Check that **both** of you added the other.
3. Move the phones into the same room and wait a minute.
4. Turn the switch off and on again, on both phones.
5. Some phones stop apps in the background. In Android's settings, allow Pathweft to use the battery without restrictions.

If Android says the app is not compatible with your phone, its Android version is too old or it is a 32-bit system, which Pathweft does not support.

Still stuck? Write to support@pathweft.com, or open an issue on the project page. Say which phones you have, which Android version and which Pathweft version (at the end of **Settings**), and what you saw. The project page is public, so leave out your contact card and your messages there.

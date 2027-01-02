<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# NEWS

## 0.8.4 (unreleased)

`0.8.4-rc1` (2027-01-01) is the first release candidate for 0.8.4.

- A shared address book or calendar whose share ended while you still had unsent local
  changes tried to reconnect after a restart, showing a server error over the notice that
  the share had ended. Now it stays offline until you delete it locally or the share
  returns.
- With `0.8.4-rc1`, Evolution used much more memory while a calendar with repeated
  events changed, for example on a busy server. Now each change reaches the calendar
  view once.
- An event whose formatted (HTML) description started with `;` lost that leading
  semicolon on import or after a save outside the editor. Now the leading semicolon
  stays.
- An event repeated each second or minute, had a very large number of occurrences, or
  repeated each hour since a date that is very long ago. Anyone can send you such an
  invitation. The calendar then stopped, also after a restart. Now Evolution shows only
  the first occurrence of such an event, and the rule stays as it is on the server.
- An event had two reminders on the screen, and you dismissed both. Only the first
  dismissal reached the server, so your other devices still showed the second
  reminder. The same occurred when the event changed while its reminder was on the
  screen. Now each dismissal reaches the server.
- Someone invited you to only one day of a repeating event, and you answered from the mail.
  The server refused the answer, and a cancellation of that day did nothing. Now the
  organizer gets your answer, and a cancelled day leaves the calendar. A cancellation of a
  different day shows no error any more.
- You declined an invitation to a repeating event. A day with a guest list of its own could
  stay without your answer. Now the organizer gets your answer for that day too. An answer
  that you gave only for one day stays.
- You accepted two invitations whose time zones have the same name but different rules, for
  example "Customized Time Zone" from Exchange. The second event got the time zone of the
  first one, so it was at a wrong time, also on the server. The same occurred when you
  copied or moved such events from other calendars. Now each event gets its own time zone.
- You moved a repeating event to another time of the day, for all occurrences or for one and
  all later ones. A day that you had deleted returned, a day that you had changed showed two
  times, and the last day could disappear, also on the server. Now these days move with
  the event.
- You selected another time zone for a repeating event, or changed it to or from "all day". A
  day that you had deleted returned, a day that you had changed showed two times, and the
  last day could disappear, also on the server. Now these days move with the event. This
  also applies to "This and Future", with days after a change to or from summer time.
- You worked offline, moved a repeating event, and then changed it with "This and Future".
  A day that you had deleted could return, and a day that you had changed could show two
  times, also on the server. The same occurred when you moved the new event again. Now these
  days move with the event, also if the editor of such a day was open before the move.
- You worked offline, and two programs changed the same day of a repeating event. The day
  could then show two times, the second change could be lost, and a deleted day could
  stay. Now the day has one entry, and each change stays.
- You ended a repeating event with "This and Future" or "Delete this and all future", and
  then changed something else in it, for example its title. The first day that you had
  removed returned, also on the server. The same occurred with an end from another program.
  Now the last day stays, unless you select another end.
- The editor of a repeating event with an end was open, and another device moved the event
  or gave it a later end. You then saved the editor, for example with a new title. The
  last day could disappear, or the later end was lost, also on the server. A new end that you
  selected in this editor could also be lost, or be one day too early. Now both changes stay.
- The editor of one day of a repeating event was open, and another device or you moved the
  event to a different time, or to the time zone UTC. When you then saved only that day, it could show two times, or
  lose a change of the other device, also on the server. Now the day has the new time of the
  event. This also applies to an event that you made and moved offline, if the editor stayed
  open until you were online again.
- The editor of a repeating event was open, and another device or you moved the event to a
  different time. When you then saved the editor, a day that you had changed lost its change,
  or a day that you had deleted returned, also on the server. Now these days stay.
- The editor of a repeating event was open, and another device changed the event. You then
  selected another time zone. A day that you had changed before could lose a new title, time
  or deletion of the other device. It also kept a copy of the new values of the event, so
  later changes of the event did not reach that day. Now both changes stay. If both
  sides select a different time zone, deleted days also stay deleted.
- You selected another time zone for a repeating event while offline, and another device added
  an extra day to it. That day moved by some hours, also on the server. An extra day that the
  other device deleted returned. Now both stay as the other device left them.
- The editor of an event was open, and another device changed the event. You then changed the
  same property offline, and saved the older editor. Your first offline change was lost with
  no message. Now it stays. The same occurred for one day of a repeating event if the other
  device moved the event to a different time.
- You moved an event that repeats each second week on several days to other days or to the other
  week. A day that you had deleted returned, and a changed day showed two times. Now they move
  too.
- You changed a repeating event two times offline, and the editor of the second change was
  already open before the first one. The last day that you had selected could be lost, or be
  one day too early. Now the event ends on the day that you selected.
- You moved an event that repeats each week to a different day of the week, for example from
  Monday to Tuesday. A day that you had deleted returned, and a day that you had changed
  showed two times, also on the server. Now these days go to the new day of the week. This
  also applies to "This and Future", and to a move on another device.
- You moved an event that repeats each second week, or each second day, to the weeks or days
  between. A day that you had deleted returned, and a day that you had changed showed two
  times, also on the server. Now these days move with the event.
- You moved an event that repeats each month or each year, or on several days of the week, to
  other days. A day that you had deleted returned, and a day that you had changed showed two
  times, also on the server. Now these days go with the event.
- The editor of a repeating event with a changed day was open for a long time, and another
  device changed the event many times. When you then saved the editor, all these changes went
  away with no message. Now Evolution tells you that it cannot save this old version.
- You worked offline and saved an editor from before many changes of another device. Later,
  when you were online again, the server refused this save, and your earlier offline changes
  of the event were lost too, or the changes of the other device went away with no message.
  Now Evolution tells you at once that it cannot save this old version, and all changes stay.
- You worked offline and saved a contact from an editor that was older than many changes of
  another device. When you were online again, your earlier offline changes of the contact were
  lost. Now Evolution tells you at once that it cannot save this old version.
- The editor of one day of a repeating event was open, and another device or you moved the
  event. When you then saved with "This and Future", the new event had the old time, that day
  could show two times, and a day that you had deleted could return, also on the server. Now
  the new event has the new time and its correct days.
- A repeating event ended exactly at the start of its last occurrence, and you changed
  this last occurrence with "This and Future". In a time zone east of UTC, the day
  then showed two times, also on the server. Now it shows one time.
- A repeating event with a fixed number of occurrences started on a day that its rule
  does not give, for example on a Monday with a rule for each Tuesday. Evolution showed
  one day more than your other devices. If you changed or deleted a later day and all
  future ones, the last day before it also disappeared from the other devices. Now each
  device shows the same days.
- You changed the first day of a repeating event and all future ones, and that day was
  gone from the event, or the event had an additional date before it. For example, you
  or another client had deleted or moved the day while the editor was open. The old
  event then stayed beside the new one, often with no end. Now it ends. The same
  occurred if the event started on a day that its rule does not give, for example on
  a Monday with a rule for each Tuesday, and you changed the first Tuesday.
- An all-day repeating event had an additional date before its start. A change of its
  first regular day and all future ones removed the occurrences that you had changed
  before, with no message. Now they stay.
- The editor of an event was open, and you changed the same event in the calendar
  while offline. For example, you deleted one of its occurrences or moved it to a
  different time. When you then saved the editor, that change was lost, with no
  message. Now it stays, unless you changed the same field in the editor.
- You changed one occurrence of a repeating event while its editor was older than a
  change of another client to the whole event. The occurrence could keep the old title,
  color, place and other values of the event, also on the server, with no message. Now
  the server gets only your change.
- The editor of one occurrence was open while another client set an earlier end for the
  repeating event. In a time zone such as New Zealand, your change could go to the day
  before, also on the server. Now it stays on its own day.
- You changed only the reminders or the categories of one occurrence of a repeating
  event. With a Stalwart server, this change was lost, with no message, and you could
  not take back such a change. The same occurred when you dismissed a reminder of
  one occurrence. Now the server gets these changes.
- You added a reminder to an event, and another client did the same before the calendar
  showed it. One of the two reminders was lost, with no message. For one occurrence of
  a repeating event, the same occurred with categories and with changed reminders. Now
  the changes of both sides stay.
- Another client removed the last reminder or category of one occurrence of a repeating
  event. With some servers, but not with Stalwart, Evolution still showed it. If you
  then changed the reminders or the categories of this occurrence, your change was
  lost, with no message. Now the removed one goes, and your changes stay.
- You deleted one occurrence of a repeating event that you had changed before, or
  another client did this or undid the change. The whole event then disappeared
  from the calendar view until you opened the calendar again, and you could get no
  reminder for it. The same occurred when you moved such an occurrence to a day that
  the view did not show. The server still had the event. Now the other occurrences
  stay in the view, with their reminders.
- A repeating event had an additional date before its start, and you deleted its first
  regular occurrence and all future ones. With Evolution 3.58 or later, the whole
  event was deleted from the server. Now the additional date stays.
- You changed one occurrence of a repeating event, and its editor stayed open after
  "Save". In each time zone but UTC, the editor then showed the title and the date of
  the whole series. A second save wrote them over your change, with no message. Now
  the editor shows the occurrence that you saved.
- You changed an event or a contact offline, and the connection broke during the
  upload. When you then changed the same text again, the second change was lost
  with no message. Now it reaches the server.
  This is also true if you move the event to another calendar offline.
- The same could happen to a file of an event: a file that you removed and added
  again was lost, a file that you added and removed stayed on the server, and a
  new file did not always reach the server. Now the server has the files that
  you see.
- You copied a repeating event offline, and its editor stayed open during the
  upload. A change of an occurrence and all future ones then failed with "Object
  not found". Now it is saved. For a new event, such a change from the first
  occurrence on undid what another client had changed since then, with no
  message. Now that change stays.
- You had an occurrence of a repeating event open in the editor while another
  client changed the event. When you then saved this occurrence and all future
  ones, they got the old values back, for example an old description or guest
  list, with no message. Now they keep the change of the other client.
  This is also so if that client moved the event or deleted this occurrence.
- You added a file to an event, and the event already had a different file with
  the same name. The new file then replaced the older one on the server, with no
  message. This also applied to a file of one occurrence and a file of its
  series. Now both files stay.
- You gave one occurrence of a repeating event its own place, alarm or tag, and
  then removed the place, the alarm or the tags of the series. Some servers, for
  example Stalwart, refused each try to save this. Now it is saved, and the
  occurrence keeps what it showed.
- You deleted an occurrence offline that you or the server had changed before.
  The upload put it back, with no message. The same could happen when you deleted
  an occurrence and all future ones. Now they stay deleted.
- You deleted an occurrence and all future ones. One of them came back if it had
  a value that Evolution does not show in full, for example the answer of one
  guest. Now it stays deleted.
- You had a repeating event open in the editor while another client deleted an
  occurrence that had a change of its own. When you then saved the event, that
  occurrence came back with no message. Now it stays deleted.
- You had a repeating event open in the editor while another client deleted its
  first occurrence. When you then made it an event that does not repeat, the
  calendar did not show it any more. Now it shows the event.
- You changed an occurrence and all future ones, and a later occurrence had a
  change of its own. The calendar then showed that day two times: in the new
  series and in the old one. Now it shows the day one time, as in the new series.
- You changed an occurrence and all future ones of an event in a time zone. The
  new series was then in UTC, so after the change to or from summer time it was
  one hour wrong. Now it keeps the time zone.
- An event in a time zone with an old name, for example `Asia/Calcutta` or
  `US/Eastern`, showed at the wrong time if the system did not have the package
  with these names. A new end date of such a repeating event was also not saved.
  Now both are correct, also for the events that the calendar already has.
- You deleted an occurrence and all future ones of an event in a time zone west
  of UTC, for example New York. The occurrence that you selected then stayed.
  Now it goes too.
- You deleted the first occurrence of a repeating event and all future ones. If
  the event had a number of repetitions, it then repeated without an end. Now
  the event is deleted. Only an additional occurrence before the first one stays.
- You deleted an occurrence and all future ones of an event in a time zone east
  of UTC, for example Berlin. An occurrence a few hours earlier then lost its own
  title or time. Now it keeps them, and a file that you added to it offline. In a
  time zone such as `Etc/GMT-5`, the event also ends at the correct time.
- You changed or deleted one occurrence of an event in a time zone such as
  `Etc/GMT-5`. The server then got this for a time some hours later, so the
  occurrence stayed, or the calendar showed it two times. Now the server gets the
  correct time.
- You changed only the title of an event in a time zone such as `Etc/GMT-5`. The
  event then moved to the time zone `Etc/GMT`, so it was some hours wrong for
  each other person. The deleted days of a repeating event came back too. Now
  the event keeps its time zone, also if you select a different calendar of the
  account in the same editor.
- Offline, you changed a repeating event and selected a different calendar in the
  same editor. An occurrence that you had changed before then lost its changes, or
  Evolution said that the server did not accept the event. Now the event moves
  with all its occurrences.
- You were offline and changed one day of a repeating event that already had a
  change of its own, for example from another client or from your last save. In
  each time zone but UTC, your change could be lost with no message. Now it goes
  to the server.
- Another client changed the time zone of a repeating event while you had the
  editor of one day open. Your change then went to a different time, so the day
  showed two times or kept its old values. Now it goes to the day that you edited.
  The same is true if you changed that day and all future ones.
- You were offline and moved an event to a different calendar and back. If another
  client had changed the event, that change was lost with no message. Now it stays,
  also if you save the event again in an editor that is still open.
- You made an event a repeating one, clicked "Save", and then selected a different
  calendar in the same editor. The event moved, but Evolution said that it had
  changed on the server, and you could not save and close the editor. Now you can.
- You changed or deleted an occurrence and all future ones, and another client
  had just changed a later occurrence. That day then stayed in the old series, so
  it showed two times, or it came back. Now it goes. If you were offline, the
  change of the other client stays, so that it is not lost.
- You changed an occurrence of a repeating event offline, and another client
  deleted that occurrence. Your change was lost with no message. The occurrence
  stays deleted, but now Evolution tells you.
- Another client removed a guest from a repeating event, and one occurrence still
  had an answer of that guest. Evolution then showed wrong answers of the other
  guests in that occurrence, and an answer that you gave there offline was lost.
  Now the answers are correct, and yours reaches the server.
- You had one occurrence of a repeating event open in the editor while another
  client added or removed a guest of the whole event. When you then changed the
  answer of a guest in that occurrence, it lost the new guest and got the removed
  one back. Now the occurrence has the guests of the event.
- Another client can leave a change of a place, a reminder or a file in one
  occurrence after it removed that place, reminder or file from the repeating
  event. When you then edited that occurrence, your change was lost with no
  message. Now it reaches the server.
- An invitation can have a time zone of its own, for example "Customized Time
  Zone" from Exchange. When you accepted or saved such an event, its time could
  be wrong in other time zones, or the server refused the event. Now the event
  gets a standard time zone with the same times.
- You moved a new event offline two times, and the connection broke during an
  upload. The event could then stay in the calendar between the two moves. Now
  it is only in the last one.
- You moved a meeting to another calendar offline, and the connection broke
  during the upload. The meeting could then show two times. If you deleted one
  of the two, the server could delete the meeting and make a new one. Now it
  keeps the meeting.
- You changed one occurrence of a repeating event with a file offline, and
  then you deleted that occurrence. The file of the whole series went away on
  this computer, and no later change of the event reached the server. Now the
  file stays, and the changes go to the server.
- You copied an event with a file offline, and then you deleted the original. The
  copy lost its file and never reached the server, so the event was only on this
  computer. After an offline move to another calendar, no later change of the
  event reached the server. Now the event and its file go to the server.
- You can attach a file to one occurrence of a repeating event, for example the
  minutes of one meeting. Before, the file did not reach the server, and it was
  gone after the save with no message. You also see the files that another client
  attached to one occurrence.
- You changed one occurrence of a repeating event, and another client changed
  something different in the same occurrence, for example you the title and the
  other client the description. One of the two changes could be lost with no
  message, for example after a move to another calendar. Now both stay.
- You changed an occurrence of a repeating event offline for the first time, and
  another client changed the same field of that occurrence, for example the
  answer of the same guest. Your upload replaced the other change with no
  message. Now the value of the server stays, as after each other offline change.
- You changed a guest of one occurrence of a repeating meeting, and another
  client changed a different guest of the same occurrence, for example with an
  answer. One of the two changes was lost with no message. Now both stay.
- When the local copy of a file of an event was gone, no save of the event
  worked. If the event waited for its upload, the calendar did not upload or
  show any other change either. Now the calendar writes the file again. If
  nobody has the file, the event goes to the server without it, and a message
  tells you so.
- The times in the `Send Later` menu were not in order: "Today, 09:00" could
  stand after "Today, 21:00". Now the earliest time comes first.
- When a composer stayed open past a time in the `Send Later` menu, a click on
  that time scheduled the message for the next day. Now Evolution sends nothing,
  updates the menu and asks you to choose again.
- Before 08:00, `Snooze` > `Until Tomorrow Morning` hid a message only until
  08:00 of the same day. Now it is 08:00 of the next day.
- When you added a contact offline and its editor was still open after the
  reconnect, each save failed with "Contact not found". Now the save changes the
  contact.
- When you deleted or moved an event at the moment a refresh of the calendar
  started, the calendars of Evolution could stop until a restart. Now they go on.
- When the editor of an event stayed open while an offline change of the event
  went to the server, a field that you then set back to its old value was not
  saved. For a new event, the save could also undo what another client had
  changed since. Now Evolution saves exactly what you change in the editor.
- You copied an event offline, or you moved an event with a file, and its editor
  was open when the change went to the server. The next save in that editor
  failed, or your change stayed on this computer. Now it reaches the server.
  This also applies to the editor of one occurrence of a series. It no longer
  puts back what another client changed in the series in the meantime.
- Two files of an event had the same name, and its editor was open when an offline
  change went to the server. When you then removed one of the files, it stayed on
  the server. Now it goes.
- The editor of one occurrence of a series was open while another client changed
  the event. The save then put the old values back on the server, with no message.
  Now it saves only what you change.
- The same loss occurred in the contact editor, also for the members of a contact
  list. Now a field that you set back to its old value is saved.
- When you added or removed a member of a contact list offline, and another
  program changed a different member before the reconnect, your change was lost
  with no message. Now the list has both changes.
- When you deleted a new event at the moment its upload finished, the deletion
  could fail with "Object not found". Now the event goes.
- When the connection broke while a new event went to the server, Evolution could
  show the event two times. If you then went offline, deleted one of the two and
  changed the other one, both were gone after the reconnect. Now the event stays.
- When the connection broke while a new event went to the server, and you then
  moved the event to another calendar, the move failed. If you were offline,
  Evolution deleted the event on the server and made it again: the guests got a
  cancellation, and a change from another program was lost. Now the event moves.
- When you copied a series to another calendar offline, deleted the original, and
  the connection broke during that deletion, a later offline move of the copy to
  the first calendar lost the series on the server. Now the series stays.
- When you saved a new event at the moment its upload finished, the save could
  fail with "Object not found". Now the save works.
- When you copied a new event two times while offline, for example a paste of a
  paste, the server could refuse one of the copies with "already exists". Now
  all copies arrive. When you moved an event back to a calendar that already had
  a copy of it, the server deleted the event and made a new one, without the
  data that Evolution does not show. Now it stays the same event.
- When you deleted a message in a folder and then moved or copied it back there
  from another folder, it could leave the folder again. Now it stays.
- When you deleted a message that you had saved offline and its upload failed,
  the message was gone. Now it waits for the upload and then goes to the trash.
- When you moved a message while offline and then deleted it in the new folder,
  the message could come back after a crash. Now it stays deleted.
- When you set a star or read a message while offline, moved or copied it to a
  folder, and took the mark back there, the mark came back after the reconnect.
  Now the last click counts.
- When you moved an event to a second calendar offline and then copied it back to
  the first one, there was no copy, and a change of it changed the original. Now
  the copy is an event of its own.
- When another program moved an event to a second calendar and you moved it back
  while the first calendar was offline, the event was deleted on the server. Now
  the event moves.
- When you added an event or a contact, and another program deleted or moved it
  before the next refresh, it stayed in Evolution for good. Now it goes at the
  next refresh.
- When you imported or copied a contact or an event while Evolution loaded the
  changes of the server, a different contact or event could disappear from the
  list. It was still on the server. Now it stays in the list.
- You imported or copied a contact while offline, and the connection failed during
  its upload. When you then changed the contact, it was there two times. When
  you deleted it, it came back. Now neither happens.
- You imported or copied a contact that was already there, while offline, and the
  connection failed during its upload. When you then deleted the older one of the
  two, both were lost. Now the new one stays.
- When another program moved a contact to a different address book, and you moved
  it back before Evolution showed the change, Evolution said that the contact
  already exists. With "Cancel" at that question, the contact was lost. Now the
  contact moves back, without the question.
- When you moved an event to another calendar, the move undid a change that
  another program made after the last refresh. Now the move keeps that change.
- When you copied two messages without a `Message-ID` into a folder while you
  were offline, the second one could get lost. This needed the same size and
  the same time of arrival. Now the text must also be the same before
  Evolution takes a message as already copied.
- When you deleted a contact offline and then imported a contact list, the list
  could name the deleted contact in place of another person, and that person was
  missing. Now the list keeps the address of each person.
- When you moved an event to a second calendar offline and another program then
  moved it back, the event was deleted on the server. Now it stays.
- When you copied a message to a folder while offline and then closed Evolution,
  the copy could be lost: a message that you saved offline, or that you had read
  or flagged offline before. Now it stays, also after a crash.
- When you moved a message to the trash while offline, copied it from there to
  another folder, and then emptied the trash after the reconnect, the message
  could be gone from both folders. Now the copy stays.
- When you moved a message to another folder while offline, copied it from there
  to a third folder, and put that copy back into the first folder, the message
  could leave the first folder again. Now it stays.
- When somebody renamed a mail folder with another program while Evolution did
  not run, the changes that you had made in it offline were lost, for example
  drafts and stars. Now they go to the server. A new folder with the old name no
  longer shows the messages of the renamed one.
  This also works when Evolution had the folder open during the rename, and you
  opened it under its new name too.
- When another program exchanged the names of two mail folders while Evolution had
  them open, a click on one name could show the messages of the other folder until
  a restart, and a message that you moved there went to the wrong folder. One of
  the two could also go from the folder list. Now each name shows its own folder.
- When somebody deleted a mail folder with another program, a message that you
  had saved in it offline was lost with no message. Now it goes to the Inbox, and
  Evolution tells you so.
- You set a star, marked a message as junk or deleted it, and the connection
  failed at that moment. If Evolution then crashed, the change was lost. Now it
  is on disk, and goes to the server later.
- When another person stopped sharing a calendar or an address book with you,
  Evolution removed it together with your changes that were not on the server
  yet. Now it stays and a message tells why, and you can delete it from this
  computer without a request to the server.
- Offline, you copied a message into a folder, and then moved the original into the
  same folder, or copied it there again. Or you moved a message into a folder that had
  it already. When you then moved the message out of that folder, it could come back
  there after the reconnect. Now it does not.
- The connection broke while a waiting move or copy was sent. If you then moved the
  message on, or back, while offline, it could stay in the folder in the middle, or
  not come back to its first folder. Now your last step counts.
- Offline, you moved or copied a message into a folder that had it already. If you
  then deleted it there, emptied the trash, marked it as junk, or moved it on after
  the reconnect, it could come back to that folder. Now it does not.
- You read or starred a message, deleted it and used "Expunge" at once, or the network
  failed for a moment. The message was in the trash without the star or the read mark.
  Now it keeps them.
- Offline, you put a copy of a message into a folder, moved that copy on and then
  back. The copy could vanish from the folder, and if you deleted the original too,
  the message was lost. Now the copy stays.
- You copied or moved a message into a folder, and went offline before that folder
  showed it. If you then filed the message there again and moved it on, it stayed in
  that folder too. Now it leaves the folder, also after a restart of Evolution.
- When Evolution crashed soon after a waiting move or copy reached the server, the
  next start sent it again, and that could undo what you did with the message since
  then. Now it is sent one time.
- Offline, you copied a message into a folder, deleted the original, and then copied
  the message back. It was still deleted after the reconnect. Now it stays.
- When Evolution ended without a normal close after it had sent a star or another
  mark, and you then removed that mark, it could stay on the server. Now it goes.
- When you set a star or a label, or marked a message as read, at the moment when
  Evolution refreshed the folder, the change could vanish. Now it stays.
- When the connection broke while a message moved to another folder, and you then
  copied it back while offline and moved or copied it once more, it could be
  missing in its first folder. A message that you deleted offline could also stay
  in a folder. Now each step counts.
- You set a star, a label or the read mark, and the network failed for a moment. If
  you then removed it again, it could come back. Now it stays removed.
- In an account with no trash folder, you copied a message into another folder while
  offline, deleted the original and used Expunge. After the reconnect the original
  stayed in its folder, marked as deleted. Now it goes when the copy is made. If the
  server refuses the copy, the message shows again.
- In an account with no trash folder, a message was in the inbox and in Junk. Offline,
  you copied and deleted it in one of the two folders, used Expunge, and then marked it
  as junk or not junk in the other one. The message did not show there. Now it does.
- When you copied a contact into another address book while offline and then
  put the copy into a new list there, the contact could show two times after
  the reconnect, with a message that the server did not accept it. Now it shows
  one time.
- When you copied a contact while offline, changed the original, and the
  connection failed at the reconnect, your change could go with no message. Now
  it stays.
- When the connection failed while a copied contact went to the server, and you
  then deleted or moved the copy, it came back. Now it stays away.
- While offline, you copied a message out of the Junk folder and then moved it to the
  same folder. After the reconnect it went back to Junk. Now it stays where you put it.
- In an account with no trash folder, a message was in two folders. You moved it from one
  to the other, and the connection failed before the answer. If you then deleted it in
  the second folder and used Expunge, the message was gone, although the first folder
  still showed it. Now it stays in the first folder.
- You used Expunge or Empty Trash, and the connection failed before the answer. If you
  then undeleted the message, and emptied the trash or expunged the message in another
  folder, the message was gone, although the first folder still showed it. Now it stays
  in the first folder.
- You used Expunge, and the connection failed before the answer. If you then undeleted
  the message, it could go from the folder again at the next refresh. Now it stays.
- You marked a message as junk or as not junk, and the connection failed before the
  answer. If you showed the deleted messages and took the mark back there, the message
  could still move to the other folder. Now it stays where you see it.
- While offline, you copied a message to Junk, and the connection failed at the reconnect.
  If you then copied it there again and moved it out of Junk, it came back to Junk later.
  Now it stays out.
- You marked a copied message as junk, and the connection failed before the answer. If you
  then moved or copied it to the folder of that copy, the older mark took it out of there
  again. Now it stays.
- You marked a message as junk, the connection failed before the answer, and offline you
  marked it as not junk again. If you then copied it to Junk, it was gone from the inbox
  after the reconnect. Now it is in both folders.
- A message was in the inbox and in Junk. While offline, you copied it to another folder,
  marked that copy as junk, and then moved the message out of Junk. After the reconnect
  it was in Junk and no longer in the inbox. Now it goes where you moved it.
- In an account with no trash, you expunged a message offline that was also in another
  folder. If the message had changed on the server, also by an earlier copy or move of
  your own, it came back with no message. Now it leaves the folder. If no other folder
  has the message, it still comes back, so that nothing is lost.
- While offline, you copied or moved an event to another calendar, and its original was
  gone from the server at the reconnect. If the connection then failed before the answer,
  the event showed two times, the change of another program was lost, or an event that
  you deleted came back. Now the next try finds the event that the server has.
- The connection failed while an event that you had moved or copied went to the server, and
  you then moved it back. The server deleted the event and made it again, so guests got a
  cancellation and the change of another program was lost. Now the event moves.
- In an account with no trash, a message was in two folders. When you expunged it offline
  in both, it stayed in the second one. Now it leaves both folders.
- The connection failed while a new contact went to the server, and you or another
  program then changed that contact. The next try put the old content back, with no
  message. Now the change stays.
- A message was in Junk and in one more folder. While offline, you moved or copied it
  more than one time, and marked it as junk or as not junk. After the reconnect it could
  be in a wrong folder. Now it is where you last saw it.
- You saved an event with a time zone from an invitation that the system does not know,
  while the calendar refreshed. A save in any other calendar then had to wait for that
  refresh, and a new connection at that moment could stop the calendar for good. Now
  the save blocks nothing.
- You accepted an invitation to a repeating event, in the calendar or from the mail. The days
  that have a change of their own, for example another title, stayed without an answer. Now
  they get your answer too. A day for which you gave a different answer keeps it.
- You declined an invitation with "Send RSVP" in the calendar. The event disappeared, but the
  organizer got no answer. Now the organizer gets it.
- You gave a tentative answer to one day of a repeating event and accepted that day later. The
  second answer was lost without a message. Now the server and the organizer get it.
- You selected another time zone for a repeating event that has an additional date. That date
  could move by some hours, or show two times, also on the server. The same occurred for a new
  event that you moved offline, if the date has another time zone than the event. Now the
  additional date stays at its time.
- You selected another time zone for a repeating event that has an additional date. A changed
  or deleted date of the event could then lose that change, if it got the same date and time
  as the additional one had before. Now the change stays.
- The connection to the server failed, for example during a short loss of the network, and the
  server was then available again. Sometimes a calendar or an address book did not connect
  again. Your offline changes waited, and changes from other devices did not show, without a
  message. Now it connects again.
- You imported one day of a repeating event, or accepted an invitation to it, and the
  calendar did not have the repeating event. The message gave a reason that only a
  developer understands. Now it tells you what is missing.

## 0.8.3 (2027-01-01)

- The German translation is complete again.
- After the computer woke up from a suspend, the first save could wait for 30
  seconds and then fail, because the old connection to the server was dead.
  Now the save uses a new connection at once.
- With a server or a proxy that offers no WebSocket, a change on the server
  could stay unseen for up to 5 minutes after a suspend or a change of the
  network. Now it is at most about one minute.
- On a slow connection, a large answer of the server could end the connection
  while it still arrived, and a save that ran at that time could fail. Now the
  connection stays open for as long as data arrives.
- When you read or flagged a message in the trash, went offline and emptied the
  trash, the message came back after the reconnect. Now it is deleted.
- When you emptied the trash while offline, another program took a message out
  of the trash and deleted it again, and the server was busy at the reconnect,
  Evolution could delete that message for good. Now it stays, and shows again.
- When you declined an invitation, the connection failed, and you then accepted
  the invitation or one meeting of its series, Evolution could delete the meeting.
  Now it stays.
- When the first address of the server never answered, as with a broken IPv6
  network, new mail and other changes on the server showed only at the next
  refresh. Now the client also tries the other addresses in time.
- When you deleted a new event while its upload ran, it came back, also on the
  server. Now it stays deleted, and the server tells the guests.
- When the connection broke while a new event went to the server, and you then
  deleted the event, it could come back. Now it stays deleted, also when you
  deleted it offline or closed Evolution in between.
- When you deleted a new contact while its upload ran, it came back, also on the
  server. Now it stays deleted.
- When the connection broke while a new contact went to the server, and you then
  deleted the contact, it could come back. Now it stays deleted, also when you
  deleted it offline or closed Evolution in between.
- When you imported contacts from another JMAP account, for example from an
  exported file, some could be missing with no message: the file names each
  contact by its id in the other account, and a different contact could have
  that id here. Now all of them are imported, and contact lists in the file keep
  their contacts. A list that a different program made could also name the wrong
  persons after the import, so a mail to the list went to them.
- When you copied or moved an event from another JMAP account to a calendar, it
  could replace a different event there, because the two accounts can use the
  same id for different events. Now it is a new event. A series that you move
  keeps its changed occurrences. If the id of a series is already in use there,
  Evolution now says so. Before, the message was only "Object not found".
- When you deleted an event while offline and then copied or moved the same event
  back from a calendar of another kind, such as CalDAV, the event disappeared
  after the reconnect. Now it stays.
- A pasted event replaced the event that you copied, and Cut and Paste in one
  calendar deleted the event. Now a pasted event is a new event. The same is true
  for "Edit as New", for a copy with the mouse and for "Make this Occurrence
  Movable", which replaced the whole series with one event.
- "Move to Calendar", Cut and Paste, and a new calendar in the event editor
  deleted the event if both calendars were in the same account. A copy to the
  other calendar showed there, but the server did not have it. Now the event
  moves, and a copy is a new event.
- When you moved a meeting to another calendar while you were offline, the
  guests could get a cancellation. The meeting could also lose data that
  Evolution does not show. Now the server only moves the meeting.
- When you changed "This and Future" occurrences of a series, the occurrences
  before them disappeared. Now they stay.
- When you copied an event while offline to a calendar that already had it, the
  calendar showed it two times. If you then deleted one of the two, both were
  gone after the reconnect. Now the copy changes the event that is there.
- With about five or more calendars in one account, a change on the server
  could stay unseen until the next refresh, and a login or a save could fail:
  all calendars asked at the same time, and a server with a limit for this
  (Stalwart allows four requests) refused some of them. Now the refused
  requests wait a moment and go out again.
- When you added a contact or an event and only the read back from the server
  failed, Evolution showed an error even though the server had already saved
  it, and a second click on Save could create a duplicate. Now the save
  succeeds with the copy you sent. When the answer of the server got lost, a
  second click on Save now finds the contact that the first one made.
- When an event attachment failed to download while loading one event or saving
  with no change, the cached event could lose its file and never retry it. Now
  Evolution keeps cached files during a failed save download, retries failed
  loads on the next refresh, and downloads at most 32 files per event while
  leaving any extra files untouched on the server.
- When the mail server refused all recipients of a message, for example because
  of a wrong address, Evolution showed the message as sent. Now it shows the
  reason, and the message stays in Drafts. When the server refuses only some
  recipients, a warning names them. `Send Later` does the same.
- When you copied a message to a folder while offline and then moved the
  original to a shared account, the copy could be lost. Now it stays, also
  when you move the original after the connection came back.
- A message that waited for its upload could disappear when the cache on this
  computer could not be read during a refresh. Now it stays.
- When you saved an event with files, Evolution downloaded its files again, also
  if you changed only the title. Now it uses the copies that it already has, so
  the save of an event with a large file is faster.
- When an event with files changed, each refresh downloaded all its files again,
  also after a change of only the title. Now it downloads only files that are new.
- When a meeting was in two of your calendars and the organizer cancelled it,
  the cancellation deleted it from one calendar only. Now it goes from both.
- An import or a copy of many messages into a JMAP folder is now about two
  times as fast on a server that reports its changes at once.
- When you disabled a mail account while new mail came in, the account could
  connect to the server again by itself. Now it stays disconnected.
- "Send / Receive" and new mail on the server are faster in an account with
  many folders. Evolution asked the server what changed one time for each
  folder. Now it asks one time for all of them.
- When one occurrence of a recurring meeting had a changed reply or guest edit
  of its own, a new guest added to the series could be missing on that
  occurrence. Now the occurrence gets the new guest and keeps the reply.
- When one occurrence of a recurring meeting had a reply of its own and the
  organizer changed the time, the title or the place of that occurrence, the
  change was lost. Now it takes effect, and the reply stays.
- When you changed the time zone of one occurrence and another device moved
  that occurrence at the same moment, it got a time that nobody chose. Now it
  gets the time and the zone that you saved.
- When you or an organizer changed the time of an event and another device
  changed its time zone in the meantime, the event got a time that nobody
  chose. Now it gets the time and the zone that were saved, also for one date
  of a series.
- When another device changed the time zone of a series and you then moved the
  series, a date that the other device had moved could get a wrong time. Now
  such a date keeps its time. When one of you made an event last all day in
  the meantime, the event no longer gets a length of 24 hours by mistake.
- When you gave a whole series a new time zone, a date with a time of its own
  could stay in the old zone, although you changed that date too. When another
  device moved such a date in the meantime, it could get a wrong time. Now
  each date gets the zone that belongs to its time.
- On an account whose login name is not an email address, local free/busy
  lookups for your own calendar were empty after restarting Evolution
  offline. Evolution now remembers your calendar email address on disk for
  that account and server, so local free/busy works after an offline
  restart.
- With Evolution 3.62, the delete of a calendar or an address book could be
  dropped with no message. The calendar stayed in the list and on the
  server. Now the delete takes place.
- Free/busy lookups and calendar colour changes now refresh an expired
  OAuth 2.0 access token automatically instead of failing with an
  authentication error.
- Reconnect and rate-limit backoffs now spread retries with jitter so clients
  do not hammer a restarting server at the same instant, and sleep without
  waking the processor every 20 to 50 ms while waiting.
- Calendar colour changes and declined invitations now recover from brief
  network faults. A calendar colour change that fails to upload retries on
  the next refresh instead of staying unsent. A declined invitation whose
  server cleanup fails is removed on the next refresh so it does not appear
  in the calendar.
- A draft or another message that you saved into a folder while offline did
  not open before it was on the server. Now it opens, also offline.
- A message that you saved into a folder while offline was lost, with no
  notice, when it was too large for the server. Now it stays in the folder
  on this computer, and a warning tells you. You can copy it to a local
  folder or delete it. A move to another folder of the account gives an error.
- A message that you saved into a folder while offline stopped each later
  synchronisation of that folder when the server or a proxy refused its size
  without a limit in advance. Now the warning about its size comes here too.
- When the content of such a message was missing on this computer, the message
  went away with no notice. Now a warning tells you.
- When you moved a message out of a shared folder that you may only read, into
  a folder of your own account, Evolution showed an error but left a copy
  there. Now nothing changes, and the error tells you the reason. You can
  still copy the message.
- When a move between two accounts failed because the connection broke, and
  you set a star on the message before the next try, the star was lost. Now
  the moved message has it.
- When the server refused several changes for different reasons, you saw only
  the first reason. Now a warning shows the others.
- A folder whose last message another client had deleted could fail to open
  while offline. Now it opens and is empty.
- When the connection broke while you saved a draft, the draft could be in the
  folder two times after the next save. Now Evolution looks for the first one.
- When Evolution crashed while offline, a deleted message could come back,
  for example the old version of a draft. Now the deletion stays.
- When the server sent a message but could not move it from Drafts to Sent,
  the message stayed in Drafts as an unsent draft, with no notice. Now
  Evolution tries the move again. If that fails too, the message is no longer
  marked as a draft, and Evolution saves its own copy in Sent. For some of
  these failures, `Send Later` said that the message was not sent.
  Evolution also does this for a message whose send lost the connection.
- When the connection was lost during a send, and you moved or deleted the sent
  copy before Evolution tried again, the message went out a second time. Now it
  goes out one time.
- When you redirected a message to two people, one after the other, and their
  addresses had the same length, the second redirect did not go out. Evolution
  showed no error. Now both go out.
- When Evolution crashed before or during the upload of a message that you
  saved while offline, a star, a label or a move of that message could be
  lost. Now they stay.
- In a shared folder where you may change only the read state, a message that
  you read and starred at the same time stayed unread on the server. Now the
  read state goes to the server.
- A star, a label or a read mark that you set at the moment when a folder
  refreshed could go away again. Now it stays.
- A message that you moved or copied while offline could later appear again
  in a folder that it had left, for example when you moved it one more time
  after the reconnect. Now it stays only where you moved it last.
- When you saved a message into a folder while offline, and moved it to
  another folder before the reconnect, the message went into the Trash. Now
  it goes into the folder that you moved it to. A copy made while offline
  was missing in the second folder; now it is there. While you are offline,
  a second move or copy of that message gives an error until the first one
  is on the server. Before, the second one replaced the first.
- A message that you put into a folder while offline was lost when its
  local copy could not be read at the reconnect, for example because
  Evolution had too many files open. Now it waits for the next try. After
  a crash during the upload, the local entry could stay in the folder next
  to the uploaded message for good. Now the next refresh removes it.
- When you changed the server of an account, a change that still waited for
  the old server could go to a different message on the new server. An
  expunge could delete that message. Now such a change is dropped. A message
  that waits for its upload stays, and goes to the new server.
- When you made a new calendar or address book, it could show two times in
  the list, if the hourly refresh ran at the same moment. Now it shows once.
- When you changed the server of an account, the contacts and events of the
  old server could stay in the list, and those of the new server did not
  show. A change or a deletion that still waited for the old server could go
  to a different contact or event on the new server. Now the list comes from
  the new server, and such a change is dropped with a message. A new contact
  or event that waits for its upload goes to the new server.
- When you added or changed a contact offline and the server refused it,
  the upload stopped there each time, and your later changes did not go to
  the server. When the picture was too large, your change was lost. Now
  the change stays on your computer, a message gives the reason of the
  server, and the other changes go on. You can correct the contact and
  save it again.
- When you added a contact offline and saved it again at the moment of the
  reconnect, the server got two copies of it. Now there is one, with your
  last change.
- When you added a contact offline and the connection broke before the answer
  of the server arrived, the next upload added the contact one more time. Now
  the upload finds the contact that the server already has.
- When you changed or deleted a contact offline, and another client changed
  it too, a notice from the server could replace your change before its
  upload. Your change was lost with no message. Now it stays, and the upload
  brings both changes together.
- When you changed a contact or an event offline and it was deleted on the
  server in the meantime, the upload stopped there each time. Changes from
  the server could also not arrive. Now the contact or event goes away, a
  message tells you, and the other changes go on.
- When you added or changed an event offline and the server refused it, the
  upload stopped there each time. Your later changes did not go to the
  server, and changes from the server did not arrive. Now the change stays
  on your computer, a message gives the reason of the server, and the other
  changes go on. You can correct the event and save it again.
- When you deleted a contact or an event offline and the server refused
  the deletion, the upload stopped there each time. Your later changes did
  not go to the server, and changes from the server did not arrive. Now the
  contact or event comes back, a message gives the reason of the server,
  and the other changes go on.
- When you changed the server of an account and opened a message before the
  folder refreshed, a different message could open. Now you get an error
  until the refresh is done, or the old message if it is in the cache.
- The text of an error could contain invisible characters from the server or
  from an invitation, and these could show the text in a wrong order. Now
  such characters are removed.
- When you changed the server of an account, an open mail folder could show
  a different folder of the new server. A message that you saved or moved
  into it, or that waited for its upload, could go to that folder. Now the
  folder keeps its path, and such a message goes to the folder with the same
  path.
- When you saved a message offline into a folder that another person shares
  with you, and then changed the server of the account, the message could be
  lost. Now it waits, and goes to the same shared folder on the new server.
- When you changed the server of an account and then moved a message with no
  connection, the message could go to a different folder, or a different
  message could move. Now the move gives an error until you are online.
- When you moved a message into another account while another program filed
  it into a second folder, the move deleted the message in the second folder
  too. Now the message stays in the second folder.
- When you moved a message that was in two folders into another account
  while another program took it out of the second folder, the move failed
  and the message was in the two accounts. Now the move removes the original.
- When you deleted an event while another program added it to a second
  calendar, the event was deleted from both calendars. Now it stays in the
  second calendar.
- When you deleted a contact while another program put it into a second
  address book, the contact was deleted from both address books. Now it
  stays in the second address book.
- When you expunged a message from a folder while another program put it
  into a second folder, the message was deleted from both folders. Now it
  stays in the second folder.
- When the local mail cache could not be read as a folder opened, the
  folder stayed empty, and a message that was deleted on the server in
  that time came back later and stayed. Now the next refresh reads the
  cache again.
- When the server said that a message you expunged does not exist, but
  still listed it, the message stayed away from the folder for good. Now
  the next refresh shows it again.
- After a crash during a refresh, or after you expunged or moved a message
  that was already gone on the server, a restart without a connection could
  not open the folder. Now the folder opens with the messages in the cache.
- To mark, move, copy or delete many messages, or to empty the Trash, is
  much faster. Evolution sent one or two requests for each message, so to
  delete 500 messages took about 52 seconds on a connection with a delay
  of 50 ms. Now one or two requests are enough for up to 100 messages.
- A message that you marked and then moved to a shared mailbox while offline
  could lose the mark when the server was busy at the reconnect. Now the move
  waits until the server has the mark.
- A message that you open for the first time opens faster on a slow network:
  Evolution sends one request for it, not two. This also halves the requests
  of "Download messages for offline use". A message from before the update
  needs the second request once.
- The first time that you open a mail folder, the message list appears sooner
  on a slow connection, because it needs one request and not three.
- When a server gives a very large mail folder in parts, a message could stay
  hidden if another client deleted a message at the same moment. Now the list
  has each message.
- To save a contact or an event is faster. Evolution asked the server two
  more times for the saved contact or event, and downloaded each new
  attachment of an event two times. Now the answer to the save has the
  contact or event, and there is one download. On a connection with a delay
  of 50 ms, an import of 500 contacts waits about 50 seconds less.
- An import of a file with many events is faster. Evolution asked the server
  for your addresses again for each event. On a connection with a delay of
  50 ms, an import of 500 events waits about 25 seconds less.
- The save or the deletion of a contact or an event could fail when another
  program wrote other contacts or events of the account at the same time, for
  example during an import. Now Evolution tries up to five times.
- When you changed a contact list after another program had deleted the
  contact of one of its members, that member lost its name and address, or
  the save failed. Now the member keeps them.
- When you accepted an updated invitation or deleted one occurrence of a
  series, and another program changed the same event at that moment, Evolution
  could show the event without that change until the next change. The same
  was possible when only a part of several changed contacts or events was
  saved. Now Evolution shows the version of the server.
- When a server gives a very large address book, calendar or folder list in
  parts, a contact, an event or a folder could stay hidden if another client
  deleted a different one at the same moment. Now the list has each of them.
- When you deleted a contact or an event that is also in another address book
  or calendar, and the connection failed for a moment, it could be deleted
  there too. The guests of a meeting then got a cancellation. Now the delete
  fails with an error and changes nothing, and you can try again.
- When you removed a member from a contact list, and the connection failed for
  a moment during the save, the member could come back with no notice. Now the
  save fails with an error and changes nothing.
- When you answered one date of a repeating meeting, and the answer of the
  server was lost, the next try could send your reply to the organizer again.
  Now it is sent one time.
- A new address book or calendar appears sooner on a slow connection, because
  its first list needs one request and not three.
- With a server that has WebSocket, each mail account and each calendar woke
  the processor about 70 times each second when nothing happened, which used
  battery. Without WebSocket it was five times each second. Now they sleep
  until the server sends something.
- Evolution waited up to 0.2 seconds for each mail account when you closed it.
  Now it does not wait.
- When you saved a message into a folder while offline, and the connection
  broke during its upload, a star or a label that you changed after that
  went away. Now the change goes to the server.
- When you copied or moved a message to an account that already had it, and
  the connection broke at that moment, the account could get a second copy.
  Now you get an error, and you can try again.
- When you deleted a folder and the connection broke before the answer of
  the server, the folder stayed in the list, and a second delete gave an
  error. Now the second delete removes it from the list.
- When the connection failed while you sent a message, Evolution sent it at
  the next try, but a copy of it stayed in Drafts. Now no copy stays there.
- A flag that you set offline could get lost when you moved the message to a
  shared mailbox offline, and then moved it again. Now the message keeps it.
- When you deleted an address book or a calendar and the server gave no answer
  at the end of the undo time, for example offline, it came back with no
  message. Now it stays deleted, and Evolution deletes it on the server at the
  next login.
- When you emptied the trash while offline, nothing was deleted, also not
  after the reconnect, and no message told you. The same was true for an
  expunge in an account with no trash folder. Now the messages go away in
  the list at once, and on the server after the reconnect. A message that
  you undelete or move out of the trash before that stays. A message that
  another program changed in the meantime also stays, and shows again.
- When you made a contact offline and put it into a contact list before the
  reconnect, the list kept only its name and address, or the save of the list
  failed. Now the contact is a member of the list.
- When the server refused a new flag or label of a message for good, the
  folder tried it again at each synchronisation, and each one failed. Now
  the message goes back to the flags and labels that the server has, and an
  error tells you the reason one time. A deleted message that the server
  does not let you delete shows again in the same way.
- While an account was offline, the background service still tried to connect
  to its server for news about calendars and address books. Now it stops, and
  it connects again when the account is online. It also stops when you turn
  off both the contacts and the calendars of the account.
- When the sign-in of an OAuth 2.0 account ran out in the middle of a large
  change on a settings page, for example the rights of a delegate for many
  folders, the page gave an error. Now it signs in again and finishes.
- `Send Later` did not see that Evolution went offline or online while the
  message window was open. After you wrote a message offline and connected
  again, it stayed disabled. Now it follows the connection at once.
- `Snooze` was in the context menu while Evolution was offline, and a click
  could still go to the server. Now it is not there until you reconnect.
- `Load image` for the photo of a contact gave no message when the photo did
  not load. Now the preview tells you, and while you are offline it asks you
  to reconnect and does not try.
- When Evolution went offline while the account settings were open, a save of
  `Server Filters` or `Vacation Responder`, and a search with `Find…`, still
  used the network. Now each one tells you that you are offline, and sends
  nothing. The text of a filter script that you changed before that is saved
  after the reconnect.
- When the connection dropped while you moved or copied a message to a
  folder of a different account, a second try could make a second copy
  there. Now the second try finds the first copy. A sign-in that ends
  during the move makes no second copy any more.
- A move of a message to another account could keep only the first part of
  the message, when the connection ended early during the move. Now the
  message stays where it is, and you get an error.
- The same could happen when you moved a message to a local folder or to a
  different account. Now the download runs again, and if the message still
  does not arrive complete, it stays where it is and you get an error.
- When another program added a tag to a contact or an event, and you changed
  its tags from an older copy, the new tag was lost. The same occurred to a
  guest of a meeting when you removed all guests, or added the first one.
  Now each tag and each guest that you did not change stays.
- On an account with a browser sign-in, push could stop when the sign-in token
  expired and the push connection ended after that. New mail and other changes
  then came only with the next check for new messages. This was so on a server
  that has no WebSocket push. Now Evolution gets a new token at once, and
  push starts again.
- A file of an event or a photo of a contact stayed missing when its
  download failed during a refresh, until somebody changed the event or the
  contact. Now each refresh tries again.
- When you removed a file from an event or a photo from a contact while the
  server could not send it, the file or the photo came back without an
  error. Now you get an error, or the change waits for the next try.
- When you removed the active filter script and the server refused a part of
  the save, or the connection broke, the account could be left with no active
  script. The server then did not filter your mail. Now the old script is
  active again. If that also fails, the message tells you.
- A change to the text of the vacation responder, while it was off, could
  activate an old filter script again. Now this occurs only when you turn the
  responder off. If the script cannot be activated again, a message tells you.
- "Send Later" reported a failure when the server accepted the message but gave
  no time for it. If you then sent it again, it went out two times. Now the
  composer closes, as after each accepted message.
- While offline, the Server Filters page showed old scripts after a change that
  you made on the same page. Now it shows the changed scripts.
- When you changed all occurrences of a recurring event, an occurrence that
  was moved or changed before kept the old title, place, length and guests.
  A new guest was not invited to it. Now it gets each change, and keeps
  only the values that were changed for that occurrence.
- Some servers and clients store the organizer of a meeting without an entry
  in the guest list. Evolution did not show that organizer. When you changed
  such a meeting, for example its title, you became its organizer on the
  server. Now Evolution shows the organizer, and your change keeps it.
- A text with a NUL character in an event or a contact was changed on the
  server when you edited a different field. Now it stays.
- The name of a file of an event could look like a different type of file. A
  hidden character that changes the text direction can show a program as a
  PDF. Evolution now shows the name without such characters. The name on the
  server stays the same.
- A calendar colour that you changed offline was lost when you logged out
  or restarted the computer before you were online again. The calendar got
  its old colour back. Now the new colour stays, and goes to the server when you are
  online. If the colour changed on the server in the meantime, that one wins.
- When you changed an event with an online meeting that has two or more features,
  for example audio and video, the server lost the list of features. Now it stays.
- When a guest answered for one occurrence of a meeting, your later changes to
  that occurrence were lost without an error. A deleted occurrence came back.
  Now the change goes to the server, and the answer of the guest stays.
- When the organizer cancelled one occurrence that you had answered, the
  cancelled occurrence stayed in the calendar. Now it goes away.
- When you changed a filter script and clicked OK at once in the account
  editor, on a slow connection the save could fail with the message that the
  filters on the server had changed. Now the save works.
- When a different page of the account editor had an error after your filter
  scripts were saved, the next OK also failed: it said that the filters on the
  server had changed. Now the next OK works.
- When the answer of the server was lost while you turned the vacation
  autoresponder off, your filter script stayed off. Now it is active again.
- The page of the autoresponder said that another program had changed it when
  only a filter script had changed, or when you clicked OK a second time. Now
  these saves work.
- When the server refused a part of the access that you gave to a delegate,
  the Delegates page did not show the part that the delegate had already. Now
  the list shows it, and a second Change writes all of it.
- On the Delegates and Sharing pages, a change that was saved looked like a
  failure when the list could not be read after it. Now the message says that
  the change is saved.
- When you typed in a filter script while the page saved it, and another
  program changed the same script at that moment, your next save replaced
  that change. Now the page keeps your text and says that the filters on the
  server changed.
- A filter script with a NUL character on the server lost the text after that
  character when you opened it. Now nothing is saved before you change it.
- A tag of an event with a space at an edge, or with two spaces in a row,
  came back after you removed it. Now it stays removed.
- When the Undo of a deleted calendar or address book could not be saved, the
  Undo button was gone, and the delete went on. Now the button shows again for
  the time that is left.
- When the connection broke while a new event that you made offline went to
  the server, the next upload could set the answer of a guest back to "no
  answer", and replace what another person had changed in the event since
  then. Now the next upload sends only what you changed.
- When the server refused the delete of a calendar or an address book, it
  came back to the list after one minute with no message. Now a warning
  tells you the reason.
- When you changed the colour of a calendar while offline, your colour could
  in rare cases replace a newer one that another client had set. Now the
  newer colour stays.
- "Mark as Junk" only set a keyword, and the message stayed in its folder.
  Now the message moves to the Junk folder, also after a mark made offline.
  "Mark as Not Junk" in the Junk folder moves it back to the folder it came
  from, or to the Inbox. A drag out of the Junk folder also takes the junk
  mark away. The Defaults page of the account settings has the
  two folder choices, as for IMAP.
- Offline, a second move of a message could hide it, or leave it in two
  folders, if the first move had reached the server and only one of the two
  folders was synchronized. Now the second move starts from the folder that
  the message is in.
- A message from an address that the server lists no identity for was
  refused by Evolution itself. Now Evolution asks which identity of the
  account to try, for Send and for Send Later. The From address stays as you
  wrote it. If the server refuses the message, Evolution shows its error.
- `Send Later` refused a message from an address with an internationalized
  domain, such as `bücher.example`, although Send accepted it. Now both use
  the ASCII form of the domain for the delivery.
- The other addresses that your account can send from are now in the alias
  list of the mail account, so you can select them in the From line. They
  come from the server. Aliases that you added yourself stay, and an alias
  that you remove does not come back.
- When another client unsubscribed or deleted a calendar or an address book,
  Evolution removed it with the changes that you made offline and that were not
  on the server yet. Now it stays until these changes are sent, or until you
  delete it. This does not apply to shared collections.
- The Flatpak extension was only in English, and its editor for filter
  scripts had no colours. Now it has the translations and the colours, and
  also the licence files.
- In a Flatpak, the bar about different versions after an upgrade named a
  command that does not stop the services. Now the bar and the log name
  `flatpak kill org.gnome.Evolution`. The bar is also in German now.
- In a Flatpak, an account on a server with a certificate from a private CA
  did not connect, also when the CA was installed on the computer. Now it
  connects, as an IMAP account does.
- In a Flatpak, `Edit in External Editor` can now open a program of the
  computer. The user guide has the steps, and also the steps for logs and
  backtraces in a Flatpak.
- When the external editor for a filter script failed, the Server Filters page
  showed nothing. Now it shows a message.
- A log that goes to a file has no colour codes now.
- Offline, a message that you moved to a folder and then copied back was only
  in the new folder after the reconnect. Now it is in both folders. A message
  that you copied and then moved could get into the Trash too, when the folder
  of the copy was gone on the server. Now it does not.
- Offline, a copy into a shared account was lost with no message, when you had
  also copied the message inside your account and then moved that copy. Now
  both reach the server.
- When you imported a file with contacts and a contact list that names them,
  the list could lose its link to these contacts and keep only their names and
  addresses. The same happened offline. Now the contacts stay in the list,
  also if the list comes first in the file, or if you deleted the contacts
  and import the file again.
- A contact list that you copied or imported from another account could name
  different persons, because both accounts can use the same short id for a
  contact. Mail to the list then went to these persons. Now such a list keeps
  the names and addresses that it came with.
- When you removed an address from an open contact list, and the list got the
  contact of this address before you saved, the contact stayed in the list.
  Now it goes away.
- When you changed a contact at the moment its upload ended, the server could
  get two copies of it, or your change could be lost. Now there is one copy,
  with your change.
- When you changed a new event while its upload ran, for example because its
  editor was open when the computer went online, the save could fail with
  "already exists", or the upload could undo your change. Now the server has
  one event, with your change.
- A contact that you added offline could be on the server two times when the
  disk was full or busy at the end of its upload. Now it is there one time.
- When a move, a copy or a junk mark reached the server during a refresh, the
  message could be missing in its new folder until the next refresh, or show
  again in the old one. Now each folder shows it correctly at once.
- A message that you had moved or copied offline could stay in a folder for
  good, when it was deleted on the server before the change went out. Now it
  goes away with the next refresh.
- When the server refused a move, a copy or a junk mark that you made offline,
  the message could be missing in the folder where another program had put it,
  or stay in the folder that it had left. Now the next refresh corrects both.
- The same could happen when you took such an offline move back, or moved the
  message on to a third folder. Now the next refresh corrects this too.
- You copied a message offline, and another program moved the original. The
  message then stayed in the list of the first folder. Now it goes away.
- When another program moved an event to a second calendar and you moved it
  back before the first calendar was up to date, the event was deleted on the
  server. Now Evolution shows an error, the event stays, and you can try again.
- When you copied an event to a second calendar offline, changed the copy and then
  moved the original there too, the original replaced the copy. Now both stay.
- When you moved an event out of a calendar and back while offline, and the server
  had the first move but its answer got lost, the event was deleted on the
  server. Now it stays.

## 0.8.2 (2026-12-28)

- When you moved an event whose description is formatted text (HTML), or
  changed it in another way outside the editor, each semicolon in the
  description became a comma on the server, for example in `&amp;`. Now the
  description stays.
- A contact or an event that has a NUL character in a text on the server
  could not be changed: each save failed with the message that it changed
  on the server. Now the save works.
- A message that was removed on the server, or that you deleted or moved,
  came back after a restart when the local mail cache could not delete
  it, for example while another program held the cache open. A message
  that you put into a folder while offline showed twice after the upload
  in the same case. Now the next refresh removes the extra copy.
- A change of the access of a delegate on the Delegates page also wrote
  the two other kinds of access, as they were when the page opened. A
  share that you made on the Sharing page after that was lost. Now only
  the access that you change is written.
- A message that you undeleted while Evolution expunged the folder was
  deleted on the server all the same. Now it stays.
- When you saved a contact or an event during a refresh and the server
  did not answer the read after the save, Evolution kept the copy of your
  save. A change by another client to that contact or event did not show
  until it changed again. Now the next refresh reads the whole address
  book or calendar.
- A very large `COUNT` or `BYDAY` number in the time zone rule of an
  invitation no longer overflows. Before, the time of the event could be
  wrong by the offset of that rule.
- An appointment that was in two calendars, or that another client had
  moved to a different calendar, was deleted from every calendar when
  you deleted it in one. Now it stays in the other calendar.
- When you deleted an appointment that another client had deleted
  already, Evolution showed an error and kept the appointment. Offline,
  such a deletion stopped the upload of all later changes of the
  calendar. Now the deletion succeeds.
- When you removed an email address or a phone number of a contact
  offline, and another device had changed the addresses or numbers of that
  contact, the save could remove the address that the other device added,
  or give the removed line the address that the other device removed. Now
  the save removes only the line that you removed.
- When you removed all email addresses or all phone numbers of a contact
  offline, the save also removed an address or number that another device
  had added. When you added the first number and another device had also
  added one, your number could replace the other number. Now the save keeps
  the entries of the other device.
- When you pressed OK in the Change dialog of the Sharing page with no
  change, a share for free/busy only became full read access, and a share
  for your own events only became access to all events. Now an unchanged
  choice keeps the share as it is.
- When you added a delegate who had access already, for example to one
  address book from the Sharing page, each kind that you left at "No
  access" lost that access. Now Add changes only the kinds that you give
  access.
- When the Subscriptions page changed a calendar or address book but
  could not read the list again, it said that the change failed and showed
  the old value. Now it shows the new value and says that only the read
  failed.
- A contact photo or key in a vCard 3.0 file whose bytes start with
  "data:" lost its bytes. Only the text after the first comma was kept.
  Now the bytes stay as they are.
- A settings page showed the reason of a server error as the server sent
  it. A character in it that changes the text direction could reorder the
  message. Now each page removes such characters, as the Sharing page did.
- A contact that was in two address books, or that another client had
  moved to a different address book, was deleted from every address book
  when you deleted it in one. Now it stays in the other address book.
- When you deleted a contact that another client had deleted already,
  Evolution showed an error and kept the contact. Offline, such a
  deletion stopped the upload of all later changes of the address book.
  Now the deletion succeeds.
- A contact list member whose name had a comma, for example "Doe, Jane",
  got mail at a wrong address, because Evolution read the name as a
  second address. Now the name is put in quotation marks.
- When you saved a contact in the contact editor, each email address and
  phone number was deleted on the server and added again. Its label and
  the details that only other clients show were lost, and a label could
  move to a different address. Now the save keeps each entry.
- The OAuth sign-in accepted a provider that named a plain-http address
  for its tokens, so a token could go over the network unencrypted. Now
  the sign-in refuses such a provider with an error message.
- A live update that the server sent over more than one line was lost,
  so a change showed only after the next refresh. Now the client joins
  the lines.
- The connection for live updates sent your password or token to the
  address that the server named for it, also when that address was on
  another server. Now it sends them only to the address of your account,
  as the other requests do.
- When you deleted one occurrence of a repeating event, a change that
  another client had made to a different occurrence was undone, or your
  deletion was dropped. Now each occurrence is saved on its own.
- When you changed one reminder of an event, a reminder that another
  client had added could be deleted. Now each reminder is saved on its own.
- When you changed only the title or another detail of an event across
  a change to or from summer time, the save also changed the length of
  the event by one hour. For a repeating event, this changed each
  occurrence. Now the length stays the same.
- On the Server Filters page, a change to a rule could delete the rules
  that another device had added. This happened after the page went from
  offline to online, or after it loaded the rules again after a save.
  Now the page starts from the rules on the server.
- The deletion of an occurrence was not saved, with no error, when you
  had answered a different occurrence of the same meeting. Now it is saved.
- A new name that you gave a calendar or an address book of a JMAP account
  went back to the server name at the next refresh or push. Now your name
  stays. The new name stays on your computer; other clients still show
  the server name.
- A message that you saved offline, for example a draft, was lost when
  you moved it after the reconnect but before it was sent to the server.
  Now the move sends the message first.
- Empty Trash could delete a message for good that you had moved out of
  the Trash while offline, when the move was not yet on the server. Now
  the message stays and the move reaches the server.
- A contact list could lose a member from its view after a network or
  server failure during a refresh, until the list changed on the server.
  Now such a refresh fails and the next refresh shows the member.
- A contact added to a contact list was lost with no message when the
  server had no card for it, for example a contact of a local address
  book. Now it stays in the list with its name and address. A contact
  with no address gives an error message.
- An edit of a contact list could remove an address that another
  program had added to the list, or bring back an address that another
  program had removed. Now the edit changes only the addresses that you
  changed.
- A guest name in an invitation that ended in two or more backslashes
  lost half of them. Now each backslash stays.
- A change to one reminder could change the recipient name of a mail
  reminder that ended in a backslash, or other details of the other
  reminders of the event. Now the server keeps them as they were.
- An all-day repeating invitation whose `UNTIL` carried a UTC time (as
  Evolution's invitation writer can send) came back from the server as a
  timed event at midnight instead of all-day. It now stays all-day and
  keeps the same end date.
- `sha256sum --check SHA256SUMS` did not find the package and the debug
  package of a release candidate, because GitHub changes `~` to `.` in the
  name of a release asset. Now `SHA256SUMS` uses the asset names.
- After a release, the APT repository could keep the old package, because
  the GitHub Pages deploy of a tag did not go live. Now the release starts
  the deploy from `master` and fails if the new version does not appear.
- The packages are compressed with xz now, not gzip: the package has
  9.3 MB, not 17.5 MB, and the debug package 30 MB, not 49 MB.
- The `nightly` APT suite has the debug packages of the last 5 builds
  only, so the site stays below the 1 GB limit of GitHub Pages. The
  `nightly` release still has those of the last 15 builds.
- The `jmap-mockd` release asset has no debug info now: 11 MB, not 50 MB.
  To rebuild it, use `cargo build --profile dist`.
- Find in Sharing and Delegates did not show a person whom only the
  description matched, or whose address used the other spelling of an
  international domain (such as `xn--bcher-kva` for `bücher`), when you
  typed a part of an address. It also gave no notice that people were
  missing. Now Find shows these people.
- Find showed a blank row for a person with no readable name and
  address. Now the row shows the id of the person.
- In the Sharing list, two folders whose names differed only by a
  leading space (such as `Work/Old` and `Work/ Old`) or that shared the
  same displayed path looked the same. Now segment spaces stay intact,
  and collections of the same kind whose names look the same also show
  their id. This includes names that differ only by a character that does
  not show, such as a zero-width joiner, or by an accent that is a
  character of its own. The Subscriptions page does the same.
- When you removed one of two equal files from an event, and another
  client had replaced the other file, the save could delete the new file.
  Now the save removes only the file that you removed.
- When you removed one file of an event and wrote its content into
  another file of the event in the Evolution cache, and another client
  had deleted the removed file, the save could delete both files. Now
  the changed file replaces the file that you changed.
- When you removed a file that another client had copied and renamed, the
  save did not see the conflict and removed the copy. Now it follows the
  conflict setting of the calendar.
- A save of a contact could overwrite the address that another client had
  changed, because the contact editor removes spaces at the start and the
  end of the address text. Now this is not an edit. The same applies to
  line ends in names and addresses.
- A guest whose name ended in a backslash could lose its address or
  disappear when an event was opened or saved. Now the address and the
  rest of the line stay intact, and an unedited guest stays unchanged on
  the server.
- A received message could change or delete the wrong meeting. This
  happened when the uid in the message was the same as the short id that
  the server gives to another event of yours. An import of several events
  could also write one event over another. Now each event stays separate.
- A received cancellation or a changed time for one meeting date failed
  with "Object not found" or "no master instance". This happened for
  each meeting that the calendar already had. A new meeting series with
  one moved date also lost that date. Now the calendar finds the meeting
  by its uid, also a uid with a backslash, a comma or a line break. A
  cancelled or declined series with a moved date no longer gives an error.
- A received change or cancellation of one meeting date could put back an
  older title or time on the server, when another client had changed the
  meeting after the last refresh. Now only the received change goes to
  the server.
- A received cancellation of one date of a meeting that you organize
  removed that date for each guest, and nobody told them. Now Evolution
  refuses it, as it does for the whole meeting.
- When the calendar could not connect to the server, a received
  invitation showed as accepted, but the calendar did not get it. Now
  Evolution shows an error.
- When the server sent one event or contact with a value of the wrong
  type, such as a negative sequence number, the whole calendar or
  address book stopped to sync, and each later refresh failed the same
  way. Now the other events and contacts sync. Evolution keeps the copy
  that it already has of the bad one, and each refresh asks for it
  again until it reads correctly. An edit of it fails and does not
  change it on the server. The log names the property that is wrong,
  and the id if the server sent one. This also applies to an event or
  contact that the server sends without its id, and to an event whose
  reminder texts the server does not send correctly. Evolution also
  keeps its copy of an event or contact that the server sends without
  its calendar or address book.
- When the server sent a member of a contact list with a wrong value, a
  save of the list could remove that member. Now, when Evolution still
  has the version of the list that you edited, the save removes only
  the members that you removed. If the server does not tell which entry
  to remove, this save fails and changes nothing.
- When the server sent a member card of a contact list with a wrong
  value, a save of the list without its old version kept the member but
  lost the name and address that the list stored for it. Now the save
  keeps them too.
- When you removed a member from a contact list after another client
  deleted the card of that member, the save reported success, but the
  member stayed on the server. Now the save removes it, if exactly one
  member without a card has the same name and address.
- When another client added a member without a card to a contact list,
  with a name and an address, a removal of an other member in Evolution
  lost that name and address, or failed as a conflict. Now the save
  keeps them.
- When you added a delegate by address, the address had to be the same
  as on the server, except for the case of ASCII letters. Now a
  non-ASCII letter in another case, such as `JÜRGEN` for `jürgen`, and a
  domain in its ASCII form, such as `xn--bcher-kva.example` for
  `bücher.example`, also find the delegate, and so does an accent that is
  a character of its own. If the server finds people by a part of an
  address, the page compares the address with those of all of them. Then
  nobody gets access when two people have the address in different
  spellings, or when that list of people is too long to check (more than
  10,000) or not complete. A message says to pick the person with Find.
  If the server finds only whole addresses and compares their exact case,
  the page cannot see another spelling. The Sharing page does the same.
- When you looked for an address with Find on the Delegates or Sharing
  page, a server that compares the exact case showed only one of two
  people whose addresses differ in case. Now Find also compares the
  address with those of all people that the server finds by a part of an
  address. A message says when the list is not complete. Two people with
  the same name and address also show their ids, and a character that you
  cannot see in an address shows as its code.
- When you picked a person with Find whose id looks like an address, the
  Delegates and Sharing pages looked up the id as an address. Then
  nobody could get access, or another person with that address got it.
  Now the picked person gets access. The dialog shows the name and
  address of the picked person until you change the text.
- The Sharing and Subscriptions pages showed a folder, address book or
  calendar name from the server with its text direction characters, so a
  name could show part of a path in the wrong order. Now these pages remove
  them, as the folder list in the sidebar does.
- A folder with many messages that carry a label with a non-ASCII name
  opened slowly: each message made a new settings object to find the
  tag of the label. Now the provider makes that object once.
- When the server refused a share and gave a blank reason, the message
  showed the raw error type of the server, which could reverse the text
  after it. Now the message shows that type only as plain text, or says
  that the server gave no reason.
- The Delegates and Sharing lists showed two addresses that differ only
  in the spaces of a quoted part, such as `"a  b"@example.org` and
  `"a b"@example.org`, as the same address. Now an address keeps each
  space, and a character that you cannot see shows as its code, for
  example `[U+200B]`.
- In the Sharing list, a subfolder whose name has nothing visible showed
  only the name of its parent and a slash. Two such subfolders looked the
  same. Now each part of the path shows the folder id when its name has
  nothing visible.
- When the user removed the Work label and a refresh came before the
  change reached the server, the label could come back. This happened when
  the server named the label `$label2` and the message had `$labelwork`.
  Now the removal reaches the server.
- In the first session of a new account, drafts and sent mail stayed in
  the folders On This Computer. The account set up its Sent and Drafts
  folders only after the next start. Now the setup waits for the first
  connection and uses the folders of the server.
- A save of a contact did not send a correction to an address when the
  correction only removed a space at the start or end of a part, for
  example `Berlin ` to `Berlin`. Now the save sends the correction.
- When another client added a second copy of a file to an event, and the
  user then removed the file in Evolution, the save could remove the copy
  of the other client and keep the old file. Now the save removes the file
  that the user saw.
- A save of an event could undo a change to a file attachment. This
  happened when two files had names with different symbols that are not
  ASCII, for example `★.txt` and `☀.txt`, and the user put the content of
  one file into the other. Now the save keeps the new content.
- The Account Summary page of the account assistant showed no receiving
  server, user name or security for a JMAP account. Now it shows the values
  of the account.
- A calendar colour from Evolution 3.57.1 or later went to the server as
  `rgb(...)`. The server and other clients can refuse or not read that
  text. Now the calendar sends the colour as `#rrggbb`.
- After the autoresponder was turned off, the filter script of the user could
  stay inactive. With EDS 3.61.2 and later, a late reload of the account
  could reset the name of the script before Evolution stored it. Now the
  page stores the name after the save and checks that the stored copy has
  it.
- The hourly refresh of an account, or a push of a calendar or address book
  change, cancelled a login that ran. A password that the user just typed
  then went away, and the account logged in with the old one. Now the
  refresh and the push wait until the login ends.
- A new, renamed, recoloured or deleted calendar or address book from
  another client showed in Evolution only after a manual refresh or the
  refresh interval of the account. Now the account follows push: the change
  shows a few seconds after the server reports it.
- An own address book or calendar that has "subscribed" off on the server
  did not show in Evolution, and Evolution had no way to show it. The new
  `Subscriptions` page in the account settings lists each address book and
  calendar with a check box that shows or hides it.
- The license is now AGPL-3.0-or-later. Releases up to and including
  0.8.2-rc1 stay under GPL-3.0-or-later.
- On Stalwart, a comment or a vendor `X-` line of an event went away from
  Evolution after a save or a refresh, but stayed on the server. Now
  Evolution keeps showing it while the event on the server does not change.
- A save in a shared or delegated calendar that changed a guest's RSVP (a
  guest who is not one of the account's own addresses) did not say who
  actually answered. Now it states the account's own address as the guest's
  "sent by", so the organizer can tell a delegate's answer from the guest's
  own.
- An event that Evolution exported or forwarded had no `SEQUENCE`, so
  another calendar read it as revision 0. Now the event has the revision
  that the server holds.
- An OAuth 2.0 sign-in service that sent a byte now and then could hold a
  connect of an account with no end. Now the token fetch stops after 10
  minutes, and the account shows "the sign-in service did not answer in
  time".
- A SIP address and a Twitter handle of a contact did not show in Evolution,
  and Evolution did not send them to the server. Now they show in the "SIP
  Address" section and in the instant messaging list, and an edit reaches
  the server. A SIP address goes to the server as a `sip:` URI.
- A change of the "Hide addresses" box of an existing contact list did not
  reach the server. Now it does.
- Each save of a contact list failed on a server that refuses the vendor
  properties of this backend, for example Stalwart 1.2.1. Now the save is
  sent again without them. The list and its contact members reach the
  server. Such a server does not store the "Hide addresses" box or a member
  with no contact.
- Non-standard `X-` calendar property names containing characters outside
  RFC 5545 `x-name` syntax (such as quotes, spaces, dots, or line breaks)
  could break iCalendar round-trips or inject extra lines on export. The
  iCalendar passthrough now keeps only valid RFC 5545 `X-` property names.
- A save of an existing contact did not send two edits: the home or work
  type of a web address, and an added, changed or removed scheduling address
  (`CALADRURI`). Now it sends them. A type or member that vCard cannot show
  stays on the server.
- The APT repository now also carries an `evolution-jmap-dbgsym` package for
  each release from 0.8.2 on. It has the debug info a crash backtrace needs.
- With Evolution Data Server 3.60, an edit of a contact removed its
  scheduling addresses from the server. Now they stay. The local copy keeps
  them on an `X-EVOLUTION-CALADRURI` line, the name that EDS uses in vCard 3.0.
- A certificate or PGP key that the user added to or removed from an
  existing contact on the Certificates tab did not reach the server. Now it
  does. The other keys of the contact keep their order and their data.
- A contact photo that the server stores as a blob with an upper-case media
  type, for example `IMAGE/JPEG`, now shows in Evolution. Before, it stayed
  hidden.
- A change to the description of an event with an HTML description kept
  the HTML type on the server, so other clients showed the new plain text as
  HTML. Now the type follows the edit.
- A change to "Web Page" or "GEO Location" of an existing event did not
  reach the server. Now a save adds, changes and removes the web page link
  and the coordinates of the place. All other data of the link and the place
  stays.
- A change to "File under" of an existing contact did not reach the server.
  Now it does. A File under value that Evolution makes from the name stays
  local, and a save of a contact with no name no longer adds one.
- Each JMAP API method response was deep-copied before decoding, adding
  temporary memory allocations and heap fragmentation when opening large
  folders. The client now moves each matched method response directly out of
  the parsed envelope without copying it.
- An organizer who also attends a meeting could not change their own answer,
  type or reply request in Evolution: the save did not send the change. It
  now reaches the server.
- A contact whose name the user cleared lost the name parts that Evolution
  does not show, for example the separator between the name components. An
  edit of a contact list lost the fields of each member entry that Evolution
  does not show, and the entries it cannot show. Now the save keeps them.
- An event whose only place the user removed kept its pointer to the main
  place (`mainLocationId`) on the server. A strict server refused the save,
  and other servers stored a pointer to no place. Now the save removes the
  pointer with the place.
- A save of a meeting after a different client changed it compared the
  guest list as one value. Thus an edit of one guest reverted the answer of
  another guest, deleted a guest that the other client added, or failed as a
  conflict. The same applied to conferences and links. Now the save compares
  each guest (by address), conference and link on its own, and only an edit
  of the same entry on both sides is a conflict. A file that the user removed
  while a different client replaced or renamed it now follows the conflict
  choice too; before, the server copy always stayed.
- Calendar reminders that send an email or play a sound were lost on import
  and on save, and the event editor did not offer them. A server event with a
  display reminder and an email reminder (common from Google) also kept every
  reminder change of the user from the server. Now both kinds go to the server
  and come back, with the subject, the recipients and the sound. A reminder
  that cannot be shown is kept on the server when another reminder changes.
- Folded vCard lines could be corrupted on import or round-trip when a
  continuation line started with a date, photo, or certificate property name,
  when a partial date value was folded across lines, or when an unquoted
  parameter value folded inside repeated tabs or spaces. Quoted-printable
  vCard 2.1 notes with embedded date-like lines could also fail to decode.
  Now the vCard importer unfolds non-quoted-printable continuation lines
  before preprocessing and skips quoted-printable continuation bodies so
  contact notes, dates, and parameters round-trip cleanly.
- With Evolution Data Server 3.60, a vCard 4.0 contact (for example from an
  imported `.vcf` file, or a new contact) lost data on the way to the server:
  the country code, coordinates and time zone of an address, the service and
  user name of an instant messaging address, and relations with more than one
  type. The book backend now reads a vCard 4.0 contact as vCard 4.0. EDS 3.60
  still drops the country code (`CC`) of an address when Evolution changes the
  contact.
- A contact whose photo or logo pointed to a local file that does not exist
  (for example from an old phone export) was not saved at all: Evolution
  showed "Error opening file". Now the contact is saved without that photo,
  and the log has a warning.
- Contacts with multiple scheduling addresses (`CALADRURI`) were exported in
  key order instead of preference rank, and scheduling URIs with leading or
  trailing whitespace or carriage returns were emitted to Evolution. Now the
  contact mapping sorts `CALADRURI` lines by `(pref, key)` and skips
  unroundtrippable scheduling URIs in both directions so preferred addresses
  appear first and server entries stay intact.
- A reminder of one moved or changed occurrence of a repeating event lost its
  own text: it showed the text of the series reminder. Now the text reaches the
  server and comes back.
- Importing `.ics` files or invitations dropped attendee delegation and group
  membership (`DELEGATED-FROM`, `DELEGATED-TO`, `MEMBER`), `FILENAME` on URI
  `ATTACH` links, lowercase `z` UTC `DTSTART` markers, and multi-valued
  `DISPLAY` parameters on `IMAGE` links. Now the calendar mapping preserves
  attendee delegation and group membership in both directions, imports URI
  `ATTACH` `FILENAME` into `Link.title`, reads lowercase `z` on `DTSTART` as
  `Etc/UTC`, and round-trips multi-valued `IMAGE` `DISPLAY` sets.
- The Google Meet link of an event from Google Calendar
  (`X-GOOGLE-CONFERENCE`) was lost on import. Now it is a virtual location on
  the server, and an export writes it back as `CONFERENCE` and as
  `X-GOOGLE-CONFERENCE`.
- A recurring event in a named time zone had its `RRULE` `UNTIL` in local
  time on export (`UNTIL=20260806T235959`). RFC 5545 requires a UTC instant
  there, and other calendar programs can end the series at the wrong time.
  Now the calendar mapping writes the UTC instant with the IANA zone data, and
  reads such a value back when a document has no `VTIMEZONE`.
- Recurring events with per-occurrence participant overrides (such as
  single-occurrence RSVPs with server keys or `sendTo`), rich or multi-entry
  location overrides (such as locations carrying a `description`), or
  `mainLocationId` overrides were hidden in Evolution and shown as plain
  `RDATE` occurrences. Now the calendar mapping renders those occurrences as
  detached `VEVENT`s with their overridden `ATTENDEE`, `ORGANIZER`, `LOCATION`,
  and `GEO` lines while keeping whole-map save guards intact so unrelated
  series edits preserve the server's `recurrenceOverrides`.
- Importing `.ics` files or invitations with HTML or styled descriptions in
  `X-ALT-DESC` (Evolution and Outlook) or RFC 9073 `STYLED-DESCRIPTION`
  (`VALUE=TEXT`) dropped the rich body and its `descriptionContentType`. Now
  the calendar mapping reads both into `description` and
  `descriptionContentType` on import and create, and writes `X-ALT-DESC`
  alongside `DESCRIPTION` for non-plain `text/*` event descriptions so
  Evolution renders HTML event previews.
- A custom label on an address, an email address, a phone number, a link, a
  calendar, an online service or a date (an Apple `X-ABLabel`) reached the
  server but was not written back to Evolution. An export or a new cache lost
  it. Now each label comes back as an Apple `itemN.X-ABLabel` group.
- Importing a calendar file lost the text of each reminder: the reminder
  showed the event title instead. A reminder with a text that came from
  another CalDAV client was not shown in Evolution at all. Now the text
  reaches the server and comes back, and such reminders show and can be
  edited.
- Importing vCard 4.0 `.vcf` files dropped `RELATED` entries keyed by a URI
  (such as `urn:uuid:...` or `mailto:...`) and lost extra relation types when
  a `RELATED` line carried multiple `TYPE` values. Now the contact mapping
  imports valid `RELATED` URI keys and multi-valued `TYPE` parameters into
  `relatedTo`, while keeping URI keys out of Evolution's plain-name relation
  fields and preserving them on the server across edits.
- With EDS 3.60, importing a vCard 4.0 `.vcf` file into a JMAP address book
  lost relations such as children and parents. EDS renames `RELATED` to
  `X-EVOLUTION-RELATED`, and the contact mapping did not read that name. Now
  every relation reaches the server.
- With EDS 3.60, a vCard 4.0 contact group imported into a JMAP address book
  reached the server with no members. EDS renames `MEMBER` to
  `X-EVOLUTION-MEMBER`, and a member named by a `urn:uuid:` URI was dropped
  on the save. Now every member reaches the server and stays through edits.
- A save of a contact list in Evolution could delete the email addresses of
  the group itself on the server. Evolution shows only the members of a list,
  so now the save keeps the group addresses.
- Importing vCard 4.0 `.vcf` files dropped `CC`, `GEO`, and `TZ` parameters on
  `ADR` lines. Now the contact mapping imports valid ISO 3166-1 alpha-2 `CC`
  codes into `countryCode`, RFC 5870 `geo:` URIs into `coordinates`, and IANA
  time zone names into `timeZone`, while keeping vCard 3.0 output clean for
  Evolution and preserving those fields on the server across edits.
- An edit of an event in Evolution could delete a file attachment on the
  server. This happened to a second copy of a file that another client
  attached, and to a file that Evolution could not download when it loaded the
  event. Now the save removes only the files that the user saw and removed.
- Events with multiple locations and a `mainLocationId` ignored
  `mainLocationId` and showed the alphabetically first location and `GEO`
  coordinates in Evolution. Now the calendar mapping prefers the
  `mainLocationId` entry (including on detached recurrence instances) before
  falling back to key order, while keeping all server locations and
  `mainLocationId` intact on unrelated edits.
- Importing vCard 4.0 `.vcf` files dropped `KIND:group` contact groups and
  their `MEMBER` entries, dropped `IMPP` handles for unslotted services (such
  as Telegram, Signal, or Mastodon) along with `SERVICE-TYPE` and `USERNAME`
  parameters, collapsed numeric `PREF=1..100` ranks to `1`, and ignored `PREF`
  on `URL`. Now the contact mapping imports vCard 4.0 groups and members,
  preserves unslotted `IMPP` services and their `SERVICE-TYPE` and `USERNAME`
  metadata, preserves numeric `PREF=1..100` ranks across properties including
  `URL`, and orders exported links by preference rank so the preferred address
  and home page land first in Evolution.
- Importing a `.vcf` file with partial birthdays or anniversaries (such as
  yearless `--05-20`, `--0520`, or Apple `X-APPLE-OMIT-YEAR` birthdays,
  year-month `1984-05`, or bare year `1984`) or a vCard 4.0 `DEATHDATE`
  silently dropped those dates. Now the contact mapping imports RFC 6350/9555
  partial dates into JSContact `PartialDate` entries and imports `DEATHDATE`
  as `kind: "death"`, while keeping them hidden from EDS 3.56 so unrelated
  edits preserve them on the server without date clamping.
- An event with two owners (RFC 8984 allows more than one) shows the second
  owner in Evolution as a plain attendee. A role change of that attendee in
  Evolution removed the owner role on the server. Now the save keeps it.
- Clearing the last Spouse, Manager, or Assistant field of a contact in
  Evolution removed every related person on the server, also the ones that
  Evolution cannot show (an entry keyed by a contact `uid`, or a relation value
  other than `true`). Now the save removes only the relations that the vCard
  showed.
- Contact phone numbers saved in Evolution's TTY, Car, ISDN, Callback, Company,
  Radio, Telex, or Assistant Phone slots lost their phone type on round-trip
  and came back as plain Other Phone, and vCard 4.0 `text`, `textphone`, and
  `main-number` (or `PRIMARY`) phone types were dropped on import. Now the
  contact mapping carries all eight RFC 9553 phone features (mapping `textphone`
  to Evolution's TTY slot) and Evolution's seven specialized phone slots across
  display, create, import, and edit saves.
- Contact X.509 certificates and OpenPGP public keys (`KEY`) were dropped when
  creating a contact with certificates or importing a `.vcf` file, and
  `cryptoKeys` stored on the server did not appear in Evolution's Certificates
  tab. Now the contact mapping carries inline X.509 and PGP keys and remote key
  URIs between `KEY` and JSContact `cryptoKeys` on display, create, and import.
- A save in Evolution of an event with a vendor `privacy` value (one that
  iCalendar `CLASS` cannot show) replaced that value with `public` on the
  server, because Evolution writes `CLASS:PUBLIC` on each save. Now the save
  keeps the server value unless you choose Private or Confidential.
- Importing a recurring `.ics` event or invitation with a non-Gregorian calendar
  scale (`RSCALE`), a non-default skip mode (`SKIP`), a malformed or zero
  `COUNT`/`INTERVAL`, or a malformed `UNTIL` silently dropped those parts,
  turning non-Gregorian series into Gregorian ones and finite series into
  unbounded ones. Now the calendar mapping preserves `RSCALE` and `SKIP`, keeps
  malformed `UNTIL` values verbatim without dropping trailing rule parts, and
  refuses unsupported or non-positive recurrence rules cleanly instead of
  storing a corrupted series.
- Importing an `.ics` file or invitation with a custom `VTIMEZONE` whose
  daylight-saving or standard-time transitions were listed as `RDATE` dates
  silently dropped those transitions on the server, and `recurrenceOverrides`
  on a server's custom `TimeZoneRule` were omitted when rendering `VTIMEZONE`
  for Evolution. Now the calendar mapping preserves observance `RDATE`
  transitions both ways through `TimeZoneRule.recurrenceOverrides` (and refuses
  malformed `RDATE` definitions instead of storing a partial time zone).
- Calendar events from a server or another client whose timestamps included
  fractional seconds (such as `start`, `created`, `updated`, `RRULE` `until`,
  or reminder triggers and dismissals) lost their start time, recurrence rule,
  or reminders in Evolution, and reminder edits were blocked. Now the calendar
  mapping truncates valid fractional seconds to whole seconds for display while
  preserving the server's timestamps on unrelated edits.
- Importing a recurring event or invitation whose skipped dates (`EXDATE`),
  extra dates (`RDATE`), or modified occurrences (`RECURRENCE-ID`) were written
  in UTC or a different time zone from the series stored those overrides under
  the wrong local time, so excluded occurrences still appeared and edited
  occurrences failed to match. Now the calendar mapping converts those
  timestamps into the series time zone using the document's `VTIMEZONE` rules.
- Saving an event that crosses a daylight-saving time change could shorten or
  lengthen it by an hour on the server, even when you only edited the title or
  notes, and importing an `.ics` file whose start and end used different time
  zones computed the wrong length. Now the calendar mapping computes the exact
  elapsed duration from the start and end time zone offsets.
- Relationships between events (`RELATED-TO`) were lost when you imported an
  `.ics` file or received an invitation. Now they are sent to the server as
  `relatedTo` on the event, and `relatedTo` entries from the server are kept on
  the calendar component in Evolution.
- The web address of an event (`URL`) was lost when you imported an `.ics` file
  or received an invitation. Now it is sent to the server as a link on the event
  (`rel: "describedby"`), and a link of that kind from the server shows as the
  event's URL in Evolution.
- The first open of a large mail folder used more memory than needed, and
  Evolution kept much of it after the open. The folder list now converts each
  batch of messages from the server before it fetches the next one. For an
  inbox of 20,000 messages, the peak memory of the open is about 16 MB lower,
  and about 12 MB less stays in use after it. The folder now also makes the
  row of each message when its batch arrives. This keeps about 10 MB less in
  use after the open of the same inbox. A full reload of a folder, for
  example after many changes on the server, now uses the same method.
- When you redirected a message and chose *Send Later*, the scheduled send
  used the original sender and recipients of the message, not your address
  and the addresses you typed. Now a scheduled redirect goes to the
  recipients of the redirect only, as *Send* does.
- The position of an event (`GEO`) was lost when you imported an `.ics` file
  or received an invitation. Now it is sent to the server as the coordinates
  of the event's place, and coordinates from the server show in Evolution.
- Files that you attached to a calendar event in Evolution were silently
  dropped on save, and binary attachments on incoming invitations were lost.
  Now the calendar backend uploads attached files as JMAP blobs, keeps them
  across edits, removes them when you delete them, fails clearly if a file
  exceeds the server upload limit, and downloads blob attachments from the
  server so Evolution shows them.
- After you saved an event, the calendar views drew it again a moment
  later, when the server reported the save back. A double-click on the
  event at that moment could get lost. Now the views draw a saved event
  only once.
- After you saved a contact, the address book sent it to the open views
  again a moment later, when the server reported the save back. Now a
  saved contact goes to the views only once.
- An invitation in the mail view did not find the copy that the server had
  already put in a calendar. The view then offered the default calendar,
  and Accept could put a second copy there. For an invitation in the
  shared Inbox of a colleague, the answer went to your own calendar, not
  to the calendar of the colleague. Now the view finds the copy, and the
  answer goes to the calendar that holds it.
- When you deleted one occurrence of a recurring meeting that you organize,
  the guests got no cancellation, also after "Delete and Send Notice". Now
  the server sends each guest the cancellation of that occurrence.
- On a Cyrus server, an answer to one occurrence of a recurring meeting
  failed when the series had no changed occurrences yet. Cyrus refused the
  change as an invalid patch, and the organizer got no reply. Now the
  answer is sent in a form that each server accepts.
- An open mail folder uses less memory. Each read message used about 540
  bytes more than an unread one, for the copy of its server keywords. Now
  the difference is about 20 bytes. For a folder of 20,000 read messages,
  this is about 11 MB less.
- Each message of an open mail folder uses about 180 bytes less memory.
  The provider kept its own columns of a message in four separate blocks.
  Now it keeps them in one block. For a folder of 20,000 messages, this is
  about 3.7 MB less.
- A message that you moved to another folder while offline could stay in
  its first folder on the server. This occurred when the folder refreshed
  after the account went online and before Evolution sent the move, and
  Evolution then saved the folder or closed. Now the move stays queued
  until the server has it.
- A search for text in the message body (for example "Body contains") of a
  JMAP folder opened each message of the folder and downloaded it. In a
  large folder this took a long time. Now the server does the search.
- A calendar colour that you changed again quickly, while the calendar
  still sent the colour before it, did not go to the server. Now the
  calendar sends the last colour that you chose.
- When you declined one occurrence of a recurring meeting in the mail, the
  organizer did not get your answer. When you accepted one occurrence, the
  server sent your answer for all occurrences. Now the server sends the
  answer for that occurrence only. The other occurrences keep your earlier
  answer.
- The `Sharing` page of the account editor shows an error in a coloured
  bar with an icon, not as plain text. A failed share has a close button,
  so you can read the rest of the page while it shows. Being offline or
  a failed load still locks the page, so these have no close button.
- The `Delegates` page of the account editor shows its status the same
  way: a coloured bar with an icon, and a close button on a failed grant,
  revoke or change.
- The `Vacation Responder` page of the account editor shows its status
  the same way: a coloured bar with an icon. Being offline or a failed
  load locks the page, so these have no close button.
- The `Server Filters` page of the account editor shows its status the
  same way: a coloured bar with an icon, and a close button on a failed
  script write or a Check that found a problem.
- Sharing with or delegating to an id the server does not know now names
  that id in the error, and tells you to check it or use Find. Before,
  the server's own text did not always name the id or say what to do.
- The `Find` dialog that the `Delegates` and `Sharing` pages open shows
  its status the same way: a coloured bar with an icon. A search that
  fails has a close button, so you can try again; a server that does not
  support directory search locks the search field and button, so this has
  none.
- A server restart during the very first WebSocket connect of a session
  used to turn off WebSocket for the rest of that session. Now the
  account retries the WebSocket connection with backoff, the same way it
  already did after a later drop.
- Importing a `.vcf` file with an Apple custom label (`X-ABLabel`) on a
  calendar URL, scheduling address, or instant-messaging handle dropped the
  label, and a custom label on a date (`X-ABDATE`) corrupted the date's kind
  into free text that a server could refuse or strip, losing the date's
  name. Now the contact mapping carries custom labels on every property that
  has one, and keeps a date's custom label as extra data alongside a valid
  kind instead of replacing it.
- Importing an `.ics` file or invitation dropped the event's own `CREATED`
  and `SEQUENCE`, so the server stamped the import time as the event's
  creation and started its revision count over at 0. Now a create sends the
  values the document states.
- Saving or importing a meeting with more guests than the server allows
  (`maxParticipantsPerEvent`) failed with the server's raw error, so a large
  invitation could not be saved, and a title change to an existing oversized
  meeting failed the same way. Now Evolution shows an error that states how
  many guests the event has, the server's limit, and that the server
  administrator can raise it.
- Importing an `.ics` file or invitation dropped a guest whose `ATTENDEE`
  line gave a plain email address with no `mailto:`. Now the calendar
  mapping reads such a line as if it had said `mailto:`, so the guest stays
  on the list.
- Importing an `.ics` file or invitation dropped `COMMENT` lines and
  unrecognized vendor properties (such as Outlook `X-MICROSOFT-CDO-*` or
  Apple `X-APPLE-*`). Now the calendar mapping keeps them and sends them
  back on export, instead of losing them silently.
- The add-on had no AppStream metadata, so software centers such as GNOME
  Software and KDE Discover could not list it. Now the `.deb` and the
  `.rpm` each ship one.
- An address book or a calendar that another user shared with you while
  Evolution ran appeared only after a restart. Now it appears at the next
  refresh of the account (60 minutes if not set), and a withdrawn share
  goes away at the same time. No password prompt shows for this refresh.
- A long error or warning message on an account editor page (Sharing,
  Delegates, Filters or Vacation) could clip inside the page's own frame
  once the window was already open. Now the window grows to show the whole
  message.
- A status message on an account editor page could leave a thin stray line
  where a shorter, earlier message used to end. Now the page always
  repaints in full when the message changes.
- A share also shows sooner: when an address book or a calendar of the
  account gets the changed session state of the server in a response (on a
  sync or a save), the account looks for new shared accounts at once, also
  without a password prompt.
- The context menu of an address book, a calendar or a mail folder of a JMAP
  account has a new item, "Share…". It opens the account editor on the
  Sharing page, with that address book, calendar or mail folder selected in
  "Item to share". The item shows only for an address book, a calendar or a
  mail folder that the account owns and that the server lets you share.
- The `.deb` package now ships with the modules stripped, and a separate
  `evolution-jmap-dbgsym` package carries their debug info. Installing it
  lets a crash backtrace show function names and lines.
- A contact with an Apple-style label or formatted address on its own, with
  no property left to label (for example after the labelled field was
  cleared), used to lose that text on a save or export. Now it stays.
- Like the `.deb`, the RPM package now ships with the modules stripped, and a
  separate `evolution-jmap-debuginfo` package carries their debug info.
- The Flatpak extension now ships its modules without debug info, about
  40 MB smaller per module. The separate extension
  `org.gnome.Evolution.Extension.evolution_jmap.Debug` carries the debug
  info. With it installed, gdb in the sandbox shows source files and lines.
- The user guide has a new section, "Report a crash". It tells how to
  install the debug package of each channel and how to get a backtrace.
- The log filter name of the JMAP client code is now `jmap_blocking`. It was
  `jmap_client`. Change a filter such as
  `EVOLUTION_JMAP_LOG=warn,jmap_client=trace` to
  `EVOLUTION_JMAP_LOG=warn,jmap_blocking=trace`.
- A JMAP server with a certificate from a private certificate authority (CA)
  did not work, also when that CA was installed on the computer. Now the
  plugin trusts the CAs that are installed on the computer, as the IMAP and
  CalDAV accounts of Evolution do.
- An event with two different attachments of the same name, or of names such
  as "a b.pdf" and "a_b.pdf", showed the second file for both. The next save
  of the event deleted the first file on the server. Now Evolution shows such
  files with a short key in the name, for example "scan (a1).pdf", and a save
  keeps both. The names on the server stay as they are.
- One event with an attachment whose name has more than about 240 bytes (80
  Chinese characters) stopped the sync of its calendar. Now Evolution shows
  such a file with a shorter name. The name on the server stays as it is.
- A guest whose pasted address had a no-break space or another Unicode space
  at the start or the end went away on save, without a message. Now the
  plugin removes the space, and the server gets the guest.
- Each save of an event also wrote a title, a description, a location or a
  category that has a space at an edge or a Windows line break, although the
  user did not change it. This replaced a change of that text by another
  client. Now a save sends only the text that the user changed.
- Each save in the contact editor also wrote a name, a note or another text
  that has a space at an edge or a Windows line break, although the user did
  not change it. This replaced a change of that text by another client. Now a
  save sends only the text that the user changed.
- The calendar of an account did not connect when the login name has letters
  that are not ASCII, for example "андрей", and the server names no mail
  address for the account. Now it connects.
- An answer to an invitation was stored as "sent by" another person when the
  server writes the user's own address with percent-encoding in one place and
  without it in another. Now both spellings are the same address.
- The account setup, the address books and the calendars refused a server or
  a mail domain with letters that are not ASCII, for example
  `münchen.example`. Only the `xn--` spelling worked. Now both work, as they
  do for mail.
- A search for the start or the end of a subject, and threading by subject,
  did not work for a subject with a direction mark, which is common in Hebrew
  and Arabic mail. Now they do. A sender name with direction controls can no
  longer show the sender's address in reverse order. A message that is
  already in the local cache keeps its old subject until the cache is made
  again.
- A built-in label (Important, Work, Personal, To Do, Later) and a label with
  a non-ASCII name lost their name and colour after the next refresh, and
  could not be removed. Now they stay. The plugin writes the built-in labels
  as `$label1` to `$label5`, as Thunderbird and the IMAP accounts of Evolution
  do, and shows a label that these set. Labels under the earlier names still
  work.
- A calendar or address book whose name, or the name of its owner, has only
  invisible characters showed as a row with no name or no owner. Now the row
  shows the id in that place.
- In the `Sharing` and `Delegates` lists, a person could hide or reverse their
  address with special characters in their own name, or push it out of the
  column with a name that looks like an address. Now the list removes such
  characters, and shows the real address first when the name looks like one.
- The `Sharing` and `Subscriptions` pages now also show the id of an address
  book, a calendar or a mail folder whose name has only invisible characters.
- A save on the Vacation Responder page removed white space at the start
  and end of the subject and the message, for example the indent of a
  Japanese paragraph. This occurred also when only the check box changed.
  Now the text stays as it is.
- A new name for a filter script could contain a tab, a line separator or a
  control character, which a server must refuse. Now the Server Filters
  page refuses it at once and tells why.
- The "Redirect to" address of a filter rule could contain an invisible
  character, for example from a paste. The rule then used that wrong
  address, so the mail could be lost if the rule kept no copy. Now the rule
  dialog refuses such an address.
- A save on the Vacation Responder page sent all fields again. This cut a
  message that contains a NUL character, and it moved a start or end time to
  midnight. Now a save sends only the fields that you changed.
- With Evolution 3.57 and later, a change to a contact with a photo, for
  example a new name, sent the photo to the server again with no image type.
  Now an unchanged photo is not sent. A new PNG, JPEG, GIF or WebP photo
  gets its image type.
- When the Contacts view was open, an address book could stop all its
  updates from the server, with no error. This occurred when a change from
  the server arrived while the view showed an earlier change. Now the
  address book refresh and the view do not wait for each other.

## 0.8.1 (2026-12-05)

- When the server cannot be reached, for example because the network is
  down, a calendar or an address book now goes offline. Then it keeps the
  events and contacts that you save and sends them when the server is
  reachable again. Before, each save failed with an error until the
  network was back, and the change was lost. The save that finds the
  server unreachable still shows an error.
- With an OAuth 2.0 sign-in, an account settings page, a send or a mail
  operation could wait with no end when the sign-in service of the account
  sent its answer very slowly. Now the wait ends after 60 seconds, and the
  page shows that the sign-in service did not answer in time.
- An address book could stay busy for up to 30 seconds after the account
  went offline, when a change from the server arrived at that moment and
  the server did not answer. Now the address book goes offline at once.
- A save to an address book or a calendar could wait about one second
  when the account renewed its sign-in token while the account went
  offline or connected again.
- A calendar colour that you changed while the calendar had no connection
  to the server, for example offline or before the first sign-in, did not
  go to the server. Now the calendar sends it when it connects again.
- An address book or a calendar could stop to synchronize until the next
  start of its service. This occurred when the account signed in again
  while a refresh read the full list from the server, which it does when
  the server cannot give the changes since the last refresh.
- When you declined a meeting invitation in the mail, the organizer did
  not get your answer if the invitation was not yet in your calendar.
  Now the server sends the answer, and the meeting does not stay in your
  calendar.
- "Delete and Send Notice" on a meeting that you organize did not tell
  the guests. Now the server sends them the cancellation. As with a
  CalDAV calendar, every delete of a meeting that you organize does this.
- A screen reader could hang Evolution when it opened a dialog of this
  plugin from a menu or a button: `Send Later` > `Custom Time…`, `Add` or
  `Change` on the `Delegates`, `Sharing` and `Server Filters` pages, and
  `Find…` in the delegate dialog. The first key press in the dialog
  stopped Evolution. Now the dialog opens after the screen reader's
  request has finished.
- The `Sharing` page of the account editor can share a mail folder with
  a person. Select the folder in the `Item to share` list. `Read and
  write` lets the person add, remove and mark messages in the folder.
  The page shows mail folders only when the server can share them.
- A first contact sync that Evolution stops no longer stores a contact
  list without its members or a contact without its photo. Before, a
  stop during these lookups left the list empty and the photo absent
  until the contact changed on the server. Evolution stops the first
  sign-in of a new account, so a new account could show this.
- Name parts that Evolution adds to a contact go to the server in the
  order of the vCard name: family name, given name, additional names,
  prefix, suffix. Before, the prefix came first and the family name
  after the additional names, against RFC 9555.
- A contact web page marked as work or home keeps that mark. Before, an
  imported vCard lost the mark on the server, and the vCard that
  Evolution got from the server did not have it.
- A chat address from a vCard 4.0 `IMPP` line keeps its work or home
  context and its preferred flag. Before, the `TYPE` and `PREF` were
  lost, and Evolution showed a work chat address as a home one.
- An account with more mail folders than the server sends in one answer
  (500 on Stalwart) shows all its folders. Before, the server refused the
  folder list, and the account showed no folders.
- The WebSocket connection stays open when the Evolution process is
  stopped and continued (SIGSTOP and SIGCONT). Before, Linux interrupted
  the wait for data, and the connection was dropped and opened again.
- When a delegate answers a meeting for a guest, the server and the
  organizer see who answered. Before, the `SENT-BY` of the attendee was
  lost, and the reply looked as if the guest had answered.
- You can give an event its own colour in the event editor. The colour
  goes to the server. A colour that another client sets shows in the
  calendar if it is a CSS colour name. One occurrence of a recurring
  event can have its own colour.
- One occurrence of a recurring event can have its own location and
  attendees. Before, the occurrence showed the location and attendees of
  the series, and a change to them in Evolution was not saved.
- A change on the server that arrives while a calendar refreshes shows
  at once. Before, the calendar could ignore the notification, and the
  change showed only after the next change or the next timed refresh
  (60 minutes by default).
- A message, contact or event that a server deletes and then stores again
  under the same id is read again at the next refresh. Before, Evolution
  kept the old copy when the delete and the new copy came in different
  pages of changes.
- A contact imported from a vCard file keeps the vCard `UID` as its
  JSContact `uid` on the server. Before, the `UID` was dropped and the
  server copy got a new `uid`, against RFC 9555. A contact created in
  Evolution still gets a new `uid`.
- A late error answer for a WebSocket request that timed out no longer
  fails the next request. Before, an error that named no request went
  to the one request still waiting, also when it was for another one.
- A push connection without WebSocket to a server whose name does not
  resolve in time tries again after the connect timeout. Before, a slow
  name lookup could stop push for as long as the system resolver waited.
- A WebSocket connect to a server whose name does not resolve in time
  gives up after the connect timeout, and a stopped operation stops it.
  Before, a slow name lookup could hold all requests of the account
  for as long as the system resolver waited.
- A WebSocket request that gets no answer in time fails alone. Before,
  its timeout closed the WebSocket, and each other request in flight
  failed with no word on whether the server ran it.
- Two requests at the same time both succeed when the server changes
  its session state between them. Before, the older answer could fail
  with "session state regressed".
- A server that sends a flood of small WebSocket messages no longer
  blocks the requests of the account, and the memory use stays low.
  Before, a request could wait as long as the flood lasted, and the
  memory use grew.
- A request over the WebSocket to a server that reads it slowly fails
  at the request timeout, and a stopped operation stops it. Before, a
  large request could hold all requests of the account with no time
  limit.
- A large attachment on a slow line can be sent and opened. The upload
  or download of a file stops when no data moves for 30 seconds. Before,
  each transfer stopped after 30 seconds in total, also when it made
  progress.
- A request that a server redirects slowly from one address to the next
  stops after the timeout for the whole request. Before, each redirect
  got the full timeout again, so one request could take minutes.
- A server with no WebSocket push that sends the head of its push
  answer slowly gets a new push connection after the head timeout.
  Before, push could stop with no message and no new try.
- A server that sends its WebSocket answer slowly gives up the WebSocket
  after the connect timeout, and the requests go over HTTP. A stopped
  operation also stops the WebSocket connect. Before, a slow answer could
  hold all requests of the account for minutes.
- A contact picture whose bytes read as text that starts like a link,
  for example `A:`, stays on the contact. Before, it was lost when
  Evolution read the contact back.
- The dialog for a filter rule keeps its width when you choose a
  condition or an action. Before, for example, the Header condition made
  the dialog wider.
- After a package upgrade, Evolution shows a bar when the background
  services still run a different version of the JMAP modules. The bar
  gives the versions and the steps to restart the services. Before, only
  the log told it.
- After a package upgrade, a process that still runs the old modules
  writes one warning to the log: the module file was replaced after the
  process loaded it. Before, nothing told that the background services of
  Evolution kept the old version until the next login.
- A new or renamed folder in a mailbox that another user shares with you
  shows when two checks of the folder list run at the same time. Before,
  the folder could stay hidden until the next folder change.
- You can delete an address book or a calendar that the server no longer
  has. Before, for example after a delete whose answer was lost, each
  later delete failed and showed the address book or calendar again,
  until the next start or a refresh of the list.
- A change on the server in the moment when Evolution connects shows at
  once. Before, a change in the short time before the push connection was
  ready could wait for the next change or the next scheduled check.
- A change on the server just before push connects is now shown also
  when push uses EventSource: on a server with no WebSocket push, and
  while the WebSocket is down. Evolution refreshes one time when the
  EventSource stream connects. Before, such a change waited for the next
  change or the next periodic refresh.
- While Send Later sends a message to the server, the message window is
  locked, as it is for Send. Before, you could edit the message in this
  time, and the server got the message without the edit.
- Send Later shows no error dialog after you close the message window.
  Before, when the message could not be prepared, an error dialog with
  no parent window could show after the window had closed. The log keeps
  the error.
- When the account wizard stops a lookup, for example when you close the
  wizard, the lookup of the `_jmap._tcp` DNS record ends at once. Before, a
  slow DNS server could keep it busy for up to 75 seconds.
- The Snooze menu shows the state of the account whose folder you have
  open. Before, when the server of a different account could not be
  asked, the menu went off with the error of that account.
- The Sharing, Delegates and Filters pages, and the snooze and send-later
  actions, show an error when an internal error stops a request. Before,
  the page stayed locked until you closed it.
- On the Filters page, a click on Check does not open the list of
  completion suggestions. Before, a click soon after you typed could open it.
- The folder list comes from the server when Evolution connects while it
  reads the folder list from the disk cache. Before, the old list from the
  disk could stay until the next folder refresh.
- A calendar keeps its colour when you change the account settings while
  Evolution adds a new calendar from the server. Before, the new calendar
  could get a second colour.
- Mail works on a server that has principals but no mail folder sharing,
  for example Cyrus 3.13. Before, the server refused the folder list,
  because Evolution asked for the share list of each folder. No folder
  showed. Now Evolution asks again without the share list.
- In the collection account wizard, you can turn the JMAP account on
  again after you turned on Mail Receive or Mail Send. Before, when the
  lookup found only one JMAP result, for example on a server with no
  OAuth 2.0, the JMAP result went off with no check box to turn it on
  again.
- The folder that you have open stays selected when a different client
  renames it. Before, Evolution selected the next folder in the tree and
  showed its messages.
- An account that you take offline while it connects stays offline.
  Before, a connect that was almost complete when you chose Work Offline
  could still keep its connection and its push stream open after the
  disconnect.
- A message no longer fails to open with "Failed to retrieve message"
  after Evolution downloaded nothing for some time. Before, Evolution sent
  a download on an old idle connection, however long it was idle. If the
  server or a device in the network had dropped that connection without a
  close, the download waited 30 seconds and failed. Now Evolution opens a
  new connection after 15 seconds of idle time. The fix is in `ureq` 3.4;
  a build needs that version or a later one.
- The folder that you have open stays selected when a different client
  renames a folder that you are not subscribed to. Before, Evolution built
  the full folder tree of the account again and lost the selection. A
  server creates a folder as unsubscribed when the client does not say
  otherwise, so this happened often with some other mail clients.
- A read that Evolution sends over HTTP while its WebSocket is down no
  longer waits for the 30 second timeout when the WebSocket comes back.
  The read goes again over the new WebSocket at once. A read that fails
  while the WebSocket is down logs at the `debug` level, not as a warning.
- After a server restart, Evolution uses the WebSocket again for its
  requests. Before, if the server refused one WebSocket connection, for
  example while it restarted, Evolution sent every request over plain
  HTTP until you closed Evolution. Now Evolution tries the WebSocket again
  after a short time. The log has one `info` line when it changes to HTTP
  and one when the WebSocket works again.
- A second "Look Up Account Details" in the collection account wizard no
  longer reads the settings of the wizard from a background thread. Before,
  a change of the account in the wizard during the lookup could crash
  Evolution.
- The Server Filters, Vacation Responder, Delegates and Sharing pages of
  the account editor now follow a change of the network state around their
  load. A page that you open while Evolution is offline loads its data
  when Evolution is online again. Before, it showed "You are offline"
  until you closed the editor. A page whose load ends after Evolution
  went offline is now read-only. Before, it was editable and a save gave
  a network error.
- A mail push no longer gets lost when the system cannot start a thread.
  Before, if the refresh thread did not start, a push that arrived at the
  same time was dropped, and the folder showed the change only at the next
  periodic refresh.
- A move or a copy of a message between your own folders and the folders
  of a shared account now works, and the server copies the message.
  Before, the server refused the move, or the message went into a folder
  of the wrong account. If the server cannot copy between the accounts,
  Evolution downloads the message and uploads it again. A move that you
  make while offline shows in the destination folder after Evolution is
  online again.
- Mail, contacts and calendars now get push notifications on the
  WebSocket that their requests use. Before, each account opened a second
  WebSocket only for push. When the WebSocket drops, push continues over
  EventSource until the WebSocket connects again.
- A mail account no longer stays "not connected" after you save it in the
  account editor. Before, if Evolution connected the account again while
  the disconnect of the save still ran, the disconnect could remove the
  new connection. Each folder refresh and each send then failed until the
  next disconnect.
- If you correct the server of an account while its first login still
  runs, a later correction now starts a new login again. Before, the
  first login, with the old server, could mark the new server as working.
  Then no edit of the account started a new login until you turned the
  account off and on.
- A message no longer goes out two times when the connection drops just
  after the server sent it. Before, Evolution kept the message in the
  Outbox and sent it again. Now the send first looks on the server for a
  submission of the same message.
- When you turn off the automatic replies, the filter script that was
  active before is active again, also after you closed and opened the
  account editor. Before, the account did not keep the name of that
  script, so no filter script was active after the automatic replies.
- On the Filters page, a rule dialog or a name dialog no longer works on
  old data. Before, if a save answered while the dialog was open and the
  script had changed on the server, OK wrote the old rule over the new one
  or did nothing. Now the page tells you to try again. Also, a save no
  longer starts while a dialog is open.
- "Edit in External Editor" on the Filters page now saves into the script
  that you opened. Before, if you removed a script above it while the
  editor was open, the text of the editor went into a different script.
- A message that you save or move into a mail folder while offline no
  longer shows two times on the server. Before, if the connection dropped
  just after the upload, the next synchronization uploaded the message
  again. Now it first looks for the message on the server.
- After the push connection to the server drops and connects again, mail,
  contacts and calendars now look for changes at once. Before, a change
  made on the server during the interruption showed only after the next
  change or the next scheduled refresh.
- An OAuth 2.0 sign-in now works through each sign-in address that the
  dialog made, not only the newest one. Before, if you clicked "Open in
  browser" or "Copy URL" again and then signed in through the earlier
  page, the server refused the sign-in and the dialog opened again.
- The Filters page no longer loses text that you type while it saves the
  script. Before, the answer of the save put the saved text back in the
  editor and moved the cursor to the end.
- The Delegates page stays locked while it writes a change, also when the
  network drops and returns during the write.
- The Filters page stays locked while Activate, Deactivate, Rename, Add or
  Remove writes to the server, also when the network drops and returns.
  Before, you could type or select another script during the write, and
  the answer of the write removed that text.
- The collection account wizard now shows only the parts that it makes.
  While a JMAP result is ticked, the other Collection results, such as
  CalDAV, and the Mail Receive and Mail Send groups are not ticked. The
  account is JMAP only, so these parts had no effect. To use one of them
  instead, tick it, and the wizard unticks the JMAP results.
- A reminder at a fixed time, such as an absolute reminder from Apple or
  Google Calendar or from an imported event, now stays on a JMAP event.
  Evolution shows it on the Reminders page of the event editor and keeps it
  when you save. Before, Evolution did not show the reminder and a save was
  refused. The event editor of Evolution 3.56 cannot make such a reminder.
- A JMAP account now has a `Sharing` page in its account settings. Use it
  to share an address book or a calendar with another person, read-only
  or read and write, and to change or stop a share. Refer to "Sharing
  address books and calendars" in the user guide.
- A JMAP calendar now gives Evolution the email address of the account,
  from the identity of the account on the server. Evolution uses it to
  find you in the attendees of a meeting, also offline. The event editor
  also no longer offers alarm types, alarm repeats and "this and prior"
  changes that a JMAP calendar cannot keep.
- Mail changes are now safe when Evolution crashes or is killed. A draft
  that you save offline, and a flag change or a move that you make
  offline, still reach the server after the next start. Before, such a
  change could be lost if Evolution stopped within a few seconds.
- A crash during a folder refresh no longer leaves messages in the list
  that the server deleted. A crash after a folder refresh no longer makes
  the next start list the whole mailbox again.
- A save of a contact or an event that comes at the same time as a
  refresh no longer replaces a newer change from another client in the
  local copy.
- File > New > Collection Account now finds a JMAP server that signs in
  with a password only and has no OAuth 2.0 metadata. It offers a JMAP
  account with a password. Before, the wizard said "Found no candidates"
  for such a server.
- Each module now holds its version: the package version and the git
  commit. `strings <module> | grep evolution-jmap` shows it. Each process
  also logs it at the `info` level when it loads a module, also with the
  default log level. Before, only the package manager knew the version,
  and that was wrong for a module that you built yourself.
- A JMAP mail account now has the option "Synchronize remote mail
  locally in all folders" on its Receiving Options page, as IMAP and EWS
  accounts have. With the option on, Evolution copies the mail of all
  folders to your computer before it goes offline, also of folders that
  you never opened. Before, a message that you never opened could not
  open offline.
- The folder option "Copy folder content locally for offline operation"
  now works for a JMAP folder. The folder keeps the option after it closes
  and after a restart, and Evolution copies the folder before it goes
  offline, also when the folder is not open. Before, the option was lost
  when the folder closed, and Evolution did not ask to synchronize.
- A new calendar of a JMAP account that has no colour on the server now
  gets a colour that no other calendar, task list or memo list uses, from
  the palette that Evolution offers. Before, all such calendars showed the
  same blue. The colour stays on your computer. A colour from the server
  always wins.
- A change to a calendar that is not a colour change, for example a
  rename, no longer sends the local colour to the server. Before, the
  first such change wrote the colour that Evolution showed, also when the
  server had no colour for the calendar.
- A colour change of a calendar on the server, for example from another
  client, no longer goes back to the server. Before, Evolution showed the
  new colour and then sent the same colour back with a second write.
- A JMAP account from File > New > Collection Account now also gets
  mail. Before, the wizard made only the address book and the calendar,
  with no mail account, no transport and no identity. This applies to the
  OAuth 2.0 and the password result. If you made an account this way,
  remove it and make it again, or add the mail part with File > New >
  Mail Account.
- A JMAP collection account no longer changes the server settings of
  its IMAP, SMTP, CalDAV or CardDAV children. Before, a ticked IMAP or
  SMTP result in the collection wizard got the JMAP server, port and
  sign-in method, and mail failed with "authentication failed".
- When the collection wizard also finds IMAP and SMTP for the server and
  the JMAP result is ticked, the mail of the account is now JMAP. Before,
  the ticked IMAP and SMTP results wrote over the JMAP mail account and
  transport. To use IMAP and SMTP instead, untick the JMAP result.
- A save on the Server Filters page that turns a Sieve script on or off
  now relies on the script state of the server alone. Stalwart 1.2.1 and
  Cyrus change that state when the active script changes. With Stalwart
  before 1.2.1, a save can again undo an activation change that another
  client made after the page loaded. Update Stalwart to 1.2.1 or later.
- New `EVOLUTION_JMAP_STALL_MS` setting for test runs: each main loop
  stall over that many milliseconds goes to the log, with the stack of
  the blocked thread.
- When another client renames or moves a mail folder, the folder tree now
  changes only the row of that folder and its subfolders. The folder that
  you have open stays selected. Before, Evolution built the full folder
  tree of the account again, and the open folder was no longer selected.
- You can close the account editor while it saves the Vacation page. Before,
  Evolution could crash when that save could not restore your Sieve script.
- A bare `EVOLUTION_JMAP_LOG=trace` now raises only this project's own
  modules. Before, it also raised the network and TLS libraries this
  project uses, and one of them logged a WebSocket upgrade request in
  full, with your sign-in token, at that level. See "Logs and debug
  output" in the user guide.
- Each line in the journal now shows the details of the event in its text,
  for example the method, the call id and the error of a JMAP call that
  failed. Before, `journalctl` showed only "JMAP method call failed".
- A JMAP account now sends every request over the RFC 8887 WebSocket
  channel, not only push notifications, when the server offers it. This
  can lower the time a mail, contacts or calendar change takes to reach
  the server, and the number of connections Evolution keeps open. Set
  `EVOLUTION_JMAP_WEBSOCKET=0` to turn this off for troubleshooting; see
  "Logs and debug output" in the user guide.
- Debug logs no longer show a password in the server address or the query
  of an event stream address. A server address with a user name and a
  password in it is now refused. Enter them in the account instead.
- For developers: the `jmap-proto` crate has one `ParseRequest` and one
  `ParseResponse<T>` in `methods` for `/parse`. `ContactCardParseRequest`,
  `CalendarEventParseRequest` and the three `*ParseResponse` names are now
  type aliases of them. Code that uses these names still compiles; a
  trait implemented for both request names now conflicts.
- A change on a calendar could wait for the next change or the next timed
  refresh when it arrived at the same moment as a new sign-in. Now the
  calendar tries again at once.

## 0.8.0 (2026-12-01)

- Ubuntu 26.04 (Evolution and Evolution Data Server 3.56) is now the
  minimum. Ubuntu 24.04 and other platforms with an older Evolution are no
  longer supported, and the code for Evolution before 3.55 is removed.
- You can now install the package from a signed APT repository at
  <https://muelli.github.io/evolution-jmap/>. It has the suites `stable`
  (final releases), `testing` (also release candidates) and `nightly`
  (each commit on `master`). Refer to `docs/apt-repository.md` for the
  install steps. The repository does not offer releases before 0.8.0:
  they are built for Ubuntu 24.04 and cannot install on 26.04.
- A click on a message is no longer lost when it comes while the add-on
  writes the keywords of that message or replays a queued move to the
  server. Before, the next folder listing could replace your change with
  the keywords of the server.
- A folder-tree cache that two refreshes wrote at the same time could end
  up corrupt, and an offline start then showed no folders. Each write now
  has its own temporary file, and an older listing no longer replaces a
  newer one.
- JMAP Push is more robust. A token refresh that comes while push starts
  or connects now reaches the new push connection. A server that accepts a
  push connection and ends it at once no longer gets a new connection
  every half second. Going offline no longer waits up to 30 seconds for a
  push connection to an unreachable server. A push refresh pass no longer
  loses its folder changes when the account is closed during the pass.
- OAuth 2.0 sign-in now works on Stalwart 1.2.1. Each authorization
  request now has a random `state`, and Stalwart 1.2.1 refuses a request
  without one. The add-on accepts an authorization code only with the
  `state` that it sent for the account (RFC 6749, section 10.12). This
  stops a forged redirect from connecting your account to a different
  account on the server.
- "Look Up Account Details" now also offers a password account when the
  server offers OAuth 2.0. The OAuth 2.0 account stays the default choice.
  Before, the lookup offered only OAuth 2.0 on such a server.
- A new collection account stays a JMAP account when the server also
  serves CalDAV and CardDAV, for example Stalwart. Before, the account
  wizard also turned on the CalDAV/CardDAV result and wrote it over the
  JMAP result. The account then became a WebDAV account and asked for a
  password, also when you picked OAuth 2.0.
- An empty OAuth 2.0 access token is now refused. Before, each request
  sent an empty bearer token and the refresh reported success.
- The Delegates and Vacation pages no longer touch freed widgets when you
  close the window while the page, or one of its Add and Change dialogs,
  is open.
- Turning off the Vacation Responder now restores the Sieve script you
  had active before you turned it on. Before, turning the responder on
  deactivated your own script, and turning it off left none active.
- The Mail Filters page also protects Stalwart 1.2.1's own
  vacation-management script, named `managed`, from an activation change.
- A mailbox you are no longer shared with could make the whole folder
  listing fail with an error, instead of just disappearing from the
  list. The client now drops it; a push notice or a Send/Receive updates
  the list in moments, otherwise the periodic refresh catches it within
  ten minutes.
- Fixed a rare crash when resolving a built-in calendar time zone, found
  with AddressSanitizer.
- A flag change made in Work Offline now reaches the server at the next
  folder refresh after Work Online. Before, it could wait until you
  changed another flag in that folder.
- On an account that also shows shared mailboxes, a new folder (for
  example Snoozed after the first snooze) no longer moves the selection to
  another folder. Before, the add-on could confuse a shared mailbox with
  one of your own and reload the full folder tree.
- Cancel now stops a request to a slow server at once. Before, it could
  wait until the connection timed out. A push connection to a server that
  does not answer also closes at once now.

### Known issues

- Double-clicking a contact card can lose the click during an address
  book refresh (upstream Evolution bug, evolution#3436).
- Snoozing a message needs a server that supports the snooze capability.
- The Delegates page shows a raw account id, instead of a name, for a
  delegate when the server has directory lookups turned off.

## 0.7.2 (2026-11-24)

- The Delegates page's Mail column, and granting, changing or revoking a
  mailbox-level delegate, now work against Stalwart. The gap was
  server-side: unlike Calendar/get and AddressBook/get, Stalwart's
  Mailbox/get leaves out a mailbox's sharing information unless a caller
  names it explicitly, so the page always read a real mail share as
  empty; the client now asks for it by name whenever the server offers
  sharing. A mail share still applies to the whole Inbox subtree, not
  one mailbox at a time.
- Activating or deactivating a Sieve script from another client is no
  longer silently undone by your own next save. Stalwart does not change
  a script's reported state for an activation-only change, so a save
  that also flips activation now compares against what was last loaded
  instead of trusting the server's unchanged state.
- Snoozing a message could leave the Snoozed folder unlisted after the
  first snooze on an account, because the folder refresh read from a
  second, internal counter that could look older than the listing
  already held. Fixed.
- The Send Later menu items could still be used offline, or on a server
  without scheduled send, because Evolution 3.55 and later keeps a
  main-menu submenu sensitive regardless of its own action's state. Each
  item is now gated directly.
- The "Edit in External Editor" button on the Server Filters page no
  longer sits below the visible area of a small account editor window.

### Known issues

- Double-clicking a contact card can lose the click during an address
  book refresh (upstream Evolution bug, evolution#3436).
- Some strings are not yet translated into German.
- Snoozing a message needs a server that supports the snooze capability.
- The Delegates page shows a raw account id, instead of a name, for a
  delegate when the server has directory lookups turned off.
- A mailbox another user has unshared with you can stay in the folder
  list until the next periodic refresh, up to ten minutes later.
- Turning on the Vacation Responder on a server that allows only one
  active Sieve script at a time deactivates your own filter script, and
  turning Vacation off again does not restore it.

## 0.7.1 (2026-11-23)

- Shared mailboxes: a mailbox another user shares with you now appears in
  the folder tree under a "Shared" folder, with one heading per owner.
  Reading, searching, moving, copying, deleting, expunging, subscribing,
  creating, renaming and deleting folders, and saving a message into such
  a mailbox all go to the owner's account, and a message deleted there
  lands in the owner's Trash. A read-only share is shown read-only. Shared
  folders show even when their owner has not subscribed to them. Marking a
  message seen or applying a label in a shared mailbox now updates the
  owner's message, not a different message of the same id in your own
  account; a mailbox that refuses the change keeps the mark local instead
  of erroring. The user guide lists the limits, including the shared
  read/unread flag.
- A new Delegates page in the account editor shows who may access your
  calendars and address books, and lets you grant or revoke access by
  level (Reviewer, Author, Editor, and free/busy only for calendars). A
  delegate can be typed as an email address, or picked with Find on a
  server that offers principal search. The page is read-only while
  offline.
- The Server Filters page became a real Sieve editor: syntax highlighting,
  a local syntax check that underlines the offending line and explains it
  in a tooltip, and word completion (Ctrl+Space, or automatically while
  typing, with no duplicate entry for a command that shares its own
  extension's name, and no reopening the list right after Tab accepts a
  word). Activate, Deactivate, Rename, Add and Remove, and the script
  text itself once it validates, are now written to the server at once
  instead of only on the account editor's OK, and an edit made while a
  background check is still running is no longer lost. An "Edit in
  External Editor" button opens the script in the editor configured for
  Evolution's External Editor plugin, or in $VISUAL or $EDITOR if none is
  configured. The page is read-only while offline and still shows the
  last loaded scripts when opened offline. A script the server holds that
  this page cannot interpret is refused safely instead of aborting
  Evolution. Tab now moves focus out of the editor.
- Offline mail changes are queued and replayed: a message moved or copied
  while offline shows in its new folder at once and disappears from the
  old one, survives quitting and restarting Evolution, and reaches the
  server when you are back online. Moving a message again before the first
  move has landed, copying and then moving, and moving a message with an
  unsaved flag change all queue correctly. A message saved while offline
  (for example a draft) is kept in a store that never expires and uploaded
  on reconnect. A queued change the server refuses for good is undone and
  the reason shown; a transport failure keeps it queued for the next
  attempt. See "Working offline" in the user guide.
- Push notifications now use the JMAP WebSocket channel (RFC 8887) when
  the server offers push over it, and fall back to the EventSource channel
  otherwise.
- The Vacation Responder page is read-only while offline, Tab leaves its
  message body instead of inserting a tab character, and its date fields
  work with a screen reader.
- Snoozing a message on a server that creates the Snoozed mailbox on first
  use now refreshes the folder list so the new folder shows.
- A tunnelled, self-hosted account's "rebase URLs" setting now also
  applies to its address books, calendars and mail, which used to try the
  real host the tunnel hides. Credentials are now also sent to a server
  configured with a plain http address on the same origin, such as a local
  tunnel.
- Cyrus IMAP interoperability: deleting a calendar works despite Cyrus's
  non-standard argument name, push stays off because Cyrus's push channel
  blocks every other request, and a server that answers an anonymous
  request with success instead of 401 no longer discards a valid OAuth 2.0
  refresh token.
- The client now respects the server's limits on concurrent requests and
  uploads, and refreshes a stale session before a sync pass instead of
  working from one the server no longer recognises.
- Mail cache fixes: "View Source" and header fetches could show a
  truncated message from a cache entry cut short by a crash, or a
  partially written one on evolution-data-server 3.52 to 3.61; both now
  fall back to the complete copy. A message whose server id starts with a
  dash was never cached; it is now. The folder-tree cache is written with
  private permissions.
- Labels: a keyword containing a space, a percent sign or a control
  character now round-trips exactly between the server and Evolution's
  labels instead of being split or lost. The user guide documents which
  labels and categories Thunderbird, Apple Mail, Fastmail and Roundcube
  share with Evolution.
- A mailbox whose name contains a line break can now be opened, and two
  mailboxes with empty or colliding names no longer merge into one folder.
- Push and refresh robustness: push no longer silently stops for an
  account after the system refuses to start a worker thread; a disconnect
  no longer waits on a slow server's folder listing; a late folder-listing
  answer can no longer overwrite a newer one; a message the server refused
  to update but still lists comes back on the next refresh.
- Calendar events with ten or more participants, unusual time zone names
  or odd whitespace no longer change on every sync round trip. A calendar
  event with a date far in the past or future no longer risks a crash
  from an internal overflow.
- Hardening against hostile input: control characters in an envelope
  address, a cross-origin redirect of a POST, server ids containing a
  slash, file: and data: URIs in calendar locations and attachments, a
  carriage return in a filter rule, a bidirectional override in a label,
  and a folder list thousands of siblings wide are all refused, escaped or
  capped before they reach Evolution.
- Fixed memory leaks in the client's session refresh and in the collection
  backend's source loading.
- Build and packaging: GtkSourceView 4 is a new build and runtime
  dependency (for the Sieve editor); the Flatpak extension builds it in.
  The mock server gained conformance checks for RFC 8984, 9610, 9661 and
  9670 and the JMAP calendars draft (see its own changelog). The release
  pipeline's own build image was missing the GtkSourceView 4 headers,
  which held up this release by one point version; it now carries them.

### Known issues

- Double-clicking a contact card can lose the click during an address
  book refresh (upstream Evolution bug, evolution#3436).
- On Stalwart 1.1.1, activating or deactivating a Sieve script from
  another client does not change the state JMAP reports, so the Server
  Filters page can silently undo that change on its next save. Reload
  the page after a change made elsewhere.
- Some strings are not yet translated into German.
- Snoozing a message needs a server that supports the snooze capability.
- The Delegates page shows a raw account id, instead of a name, for a
  delegate when the server has directory lookups turned off.
- A mailbox another user has unshared with you can stay in the folder
  list until the next periodic refresh, up to ten minutes later.
- Turning on the Vacation Responder on a server that allows only one
  active Sieve script at a time deactivates your own filter script, and
  turning Vacation off again does not restore it.
- The "Edit in External Editor" button on the Server Filters page can
  sit below the visible area of a small account editor window.

## 0.6.6 (2026-11-05)

- Fixed a security hole in the address book preview's "Load image" button
  for a contact's externally hosted photo: a contact could carry a forged
  button that fetched a URL of the sender's choosing when clicked, because
  the button always used the same fixed, guessable identifier. The button
  now gets a fresh, unguessable one on every render, so a forged button
  cannot be reached this way. This affects every release from 0.6.0 to
  0.6.5; upgrading is recommended.
- Removed the mail view's own "Load image" placeholder for a vCard photo
  attached to a message: it had the same forgeable-button flaw, reachable
  from a plain HTML message with no vCard attachment at all. It was never
  released. Evolution's own "Load remote content" setting already covers
  the mail case, so no replacement was added.
- The folder tree, and messages already read, now still show after
  starting Evolution with no network, or after restarting it offline.
- Deleting a message, emptying Trash, and expunging a folder now succeed
  while offline; the change reaches the server once you reconnect.
- The Vacation Responder, Server Filters, and Send Later pages now say
  "offline" right away, instead of waiting for a connection attempt to
  time out.
- A reconnect that keeps failing no longer loops forever: Evolution now
  falls back to the cached folder tree instead.
- "Download messages for offline use" and "Copy folder content locally"
  no longer redownload every message each time; only messages not
  already cached are fetched.
- Fixed a message that could disappear and reappear on every refresh
  when its own id needed sanitizing.
- Fixed marking a message Junk, and another client marking it Not Junk at
  nearly the same time, leaving both labels on the message.
- A contact synced from the server now gets a usable "File under" name by
  default, so Evolution's contact editor can save further edits to it
  (it used to refuse to enable Save while that field stayed blank).
- Fixed a calendar invitation or contact URL (ATTACH, IMAGE, CONFERENCE,
  ATTENDEE, ORGANIZER) gaining stray backslashes before a ';' or ','.
- Deleting a calendar or address book now also deletes its events or
  contacts, instead of leaving them behind on the server.
- Fixed a contact or calendar event from the server with a NUL byte in a
  field being saved as a truncated, malformed vCard or iCalendar document;
  the NUL byte is now replaced with a visible placeholder character
  instead.
- Hardened against a malicious or buggy server: a crafted address can no
  longer forge a second, fake address in the message list by breaking
  out of its angle brackets; a stray CR or LF in a subject or address is
  now replaced instead of planting a forged extra line; and a bidi
  override character in a subject or sender name can no longer change
  the reading direction of the columns beside it.
- Many small accessibility and keyboard fixes across the Server Filters
  page, its rule dialog, Vacation Responder, Send Later, snooze, and the
  undo-delete notice: fixed keyboard shortcuts that clashed with each
  other, made Enter confirm dialogs that used to ignore it, gave screen
  readers names for fields and buttons that had none and spoken
  announcements for status changes, and made every control reachable
  with the keyboard alone. Dialog spacing, capitalization, and ellipses
  now follow GNOME's own style consistently.

## 0.6.5 (2026-11-01)

- The Server Filters page no longer scrolls sideways. A long error message
  or a long Sieve line now wraps instead of making the page wider than the
  window.
- A rate-limited request now shows a plain sentence that tells you how long
  to wait. Before, it showed a raw technical message.
- Contact groups (mailing lists) from the server now show their name and
  members correctly in the Contact List Editor.
- Fixed a contact id that could clash with the server's own id on some
  servers, including Stalwart 1.0. The clash could make a new contact
  invisible to a group or to later changes.
- Fixed a new contact or calendar event that could stay invisible until a
  full resync, when another program on the same account made a change at
  nearly the same time.
- Saving the Vacation Responder, a Server Filters script, a contact, or a
  calendar event no longer risks silently overwriting a change another
  program made at the same time. The save now detects the conflict and
  handles it the normal way.
- Fixed two fast clicks on a snooze option, or on Send Later, sending the
  action twice.
- Fixed a crash that could happen when the composer, the Server Filters
  page, or the Undo notice was closed while one of its own dialogs was
  still open.
- Fixed a fetched contact photo that could briefly show in the wrong
  contact.
- Hardened the JMAP client against a hostile or broken server. It now
  rejects a response it did not ask for, a duplicate or out-of-order
  response, a replayed response, and a session state that goes backward.
  It no longer sends your credentials to a server response that redirects
  to another origin.

## 0.6.1 (2026-10-31)

- Added a `Server Filters` page to the account editor for servers that
  support JMAP Sieve filters. It lists and manages filter scripts, and
  offers a rules list for one managed script so most users never need
  to write Sieve by hand. If another program changes the filters while
  the page is open, the page does not overwrite that change.
- This release replaces 0.6.0, whose release build failed before
  publishing. See the `v0.6.1` tag message for detail.

## 0.6.0 (2026-10-30)

- Calendars and address books that another user shares are now shown
  as additional collections, so they can be browsed and, with the
  right permissions, edited. Deleting a shared calendar or address
  book now acts on the correct account and is only offered when the
  user actually has permission to remove it.
- An address book or calendar without write access now opens
  read-only, so Evolution greys out editing instead of letting a save
  fail afterwards.
- A shared calendar or address book's display name can no longer be
  set by its owner to hide who shared it: the name is now always
  "owner: collection name".
- The server now sends meeting invitations, updates and cancellations
  itself. A clear error is shown when the server cannot do this for
  one of the guests, and Evolution's own "do not send invitation"
  option still suppresses a single change. A plain import or backup
  restore of a meeting no longer mails its organizer by mistake, and
  neither does removing an invitation that was already cancelled.
- Dismissing a calendar reminder is now sent to the server, so the
  same reminder does not fire again on your other devices.
- Editing a contact or event that was changed elsewhere at the same
  time now follows Evolution's own conflict choice (keep mine, keep
  the server's, or fail) instead of silently overwriting the other
  change.
- An "Undo" notice now appears after deleting a calendar or address
  book collection.
- Contact photos are now uploaded and downloaded through the server's
  blob storage, handling larger images without encoding them inline.
  You are told when a photo is too large for the server to store.
- Added a "Load image" option for an externally hosted (http or
  https) contact photo in the address book preview: a placeholder and
  the URL are shown instead of loading the image automatically, and
  the photo is fetched only on request.
- Snooze is now reachable by right-clicking a message's body, not
  only through its menu button, including in a detached message
  window. Fixed the "Next Monday Morning" snooze preset landing on
  the wrong day.
- Fixed newly created mail folders becoming invisible on servers that
  default new folders to unsubscribed.
- Fixed a deadlock that could freeze Evolution while an address book
  refreshed in the background.
- Fixed a pushed folder change (for example, creating the Snoozed
  folder) sometimes jumping the mail view to a different account.
- Deleting a message now moves it to Trash as usual; it is only
  permanently removed when Trash is emptied.
- Fixed Send Later sometimes choosing the wrong outgoing identity.
- Large batches of changes that exceed a server's per-request limit
  are now split automatically instead of failing outright.
- Server rate-limit responses are now retried automatically with a
  backoff, without duplicating any writes.
- The JMAP client now refuses a server redirect that would drop the
  connection from https to http, so credentials are never sent over a
  plain connection.
- Updated the bundled TLS library (rustls-webpki, webpki-roots) to
  close two published security advisories (RUSTSEC-2026-0381 and
  RUSTSEC-2026-0382).
- Updated the German translation (fully translated, no missing or
  fuzzy strings).

## 0.5.0 (2026-10-15)

- Fixed a brand-new account silently signing in twice on its first
  connect to the server, caused by its own setup accidentally
  triggering a second sign-in.
- Editing a JMAP account's server address now triggers a fresh sign-in
  instead of needing Evolution restarted to take effect.
- Fixed an endless chain of sign-in prompts when an account's server
  address ends in a trailing dot (for example api.fastmail.com.). The
  dot names the same server and is now treated that way, sign-in
  credentials survive the server's redirect, and a redirect that
  cannot carry them is reported as a clear connection error instead
  of yet another consent window.
- A redirect to a malformed address from the server is now reported
  as an error instead of crashing the connection attempt.
- A new account's Sent and Drafts folders are now configured
  automatically from the server's own folder roles, the same way
  Inbox, Trash and Junk already were.
- Searching a folder's message bodies is now answered by the server,
  on evolution-data-server 3.58 and newer, instead of silently
  finding nothing.
- A mail, address book or calendar account whose saved sync state the
  server no longer recognises (for example after the server was
  restored from backup) now resynchronises automatically instead of
  getting stuck until its local cache is deleted by hand.
- On evolution-data-server 3.62 and newer, the mail cache is now
  written atomically, protecting it against corruption if Evolution
  is interrupted mid-write.
- On evolution-data-server 3.63.1 and newer, OAuth 2.0 account setup
  uses evolution-data-server's own OAuth2Dynamic support instead of
  this project's own implementation. There is no migration: an
  existing account using the old method needs to be set up again
  after upgrading to such a build.
- A round of interoperability fixes against real JMAP servers (tested
  against Stalwart): folder creation, calendar participants and
  notifications, and shared-resource ownership now tolerate several
  real-server quirks that used to produce spurious errors.
- Setting up or reconnecting several JMAP accounts at once no longer
  lets one slow or unreachable server's address lookup delay the
  others.
- Added a German translation.
- Updated the bundled TLS library (rustls) to close four published
  security advisories (RUSTSEC-2026-0346 through RUSTSEC-2026-0349).
- Mail, contacts and calendars have all been verified against a real
  JMAP server at real-world scale (up to 10,000 messages, 5,000
  contacts and 3,000 calendar events, including through
  evolution-data-server itself), with no correctness problems found.

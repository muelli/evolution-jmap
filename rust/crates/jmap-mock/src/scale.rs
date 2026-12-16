// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Scale seed mode for mock testing.
//!
//! Populates an account with realistic scale fixtures:
//! - Hierarchical mailboxes with standard roles and custom subfolders
//! - Realistic emails across mailboxes (threads, HTML, attachments, keywords)
//! - JSContact Cards (RFC 9610) with names, emails, phones, titles, orgs
//! - JSCalendar Events (RFC 8984) with recurrence rules and overrides

use std::collections::BTreeMap;

use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, RecurrenceRule};
use jmap_proto::contacts::{
    ContactCard, ContactEmail, ContactPhone, Name, NameComponent, Organization, Title,
};
use jmap_proto::mail::{EmailHeader, keyword, role};
use serde_json::json;

use crate::mail::EmailSeed;
use crate::state::AccountState;

/// Options configuring the volume of scale data to seed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaleSeedOptions {
    /// Total number of emails to seed across mailboxes.
    pub mails: usize,
    /// Total number of mailboxes to seed (including standard roles and subfolders).
    pub mailboxes: usize,
    /// Total number of contacts to seed in the address book.
    pub contacts: usize,
    /// Total number of calendar events to seed (with recurrences and overrides).
    pub events: usize,
}

impl Default for ScaleSeedOptions {
    fn default() -> Self {
        Self {
            mails: 100,
            mailboxes: 20,
            contacts: 50,
            events: 25,
        }
    }
}

const FIRST_NAMES: &[&str] = &[
    "Alice", "Bob", "Carol", "Dave", "Eve", "Frank", "Grace", "Heidi", "Ivan", "Judy", "Mallory",
    "Oscar", "Peggy", "Sybil", "Trent", "Victor", "Alex", "Brenda", "Charlie", "Diana", "Edward",
    "Fiona", "George", "Hannah", "Ian", "Julia", "Kevin", "Laura", "Michael", "Nora", "Oliver",
    "Paula",
];

const LAST_NAMES: &[&str] = &[
    "Smith", "Jones", "Taylor", "Brown", "Williams", "Wilson", "Johnson", "Davies", "Robinson",
    "Wright", "Thompson", "Evans", "Walker", "White", "Roberts", "Green", "Hall", "Wood",
    "Jackson", "Clarke", "Patel", "Lewis",
];

const DOMAINS: &[&str] = &[
    "example.com",
    "example.org",
    "example.net",
    "corp.example",
    "tech.example",
    "service.test",
];

const TOPICS: &[&str] = &[
    "Project Apollo",
    "Quarterly Financials",
    "Architecture Review",
    "Security Audit",
    "Infrastructure Migration",
    "Client Presentation",
    "Sprint Planning",
    "Release 2.0",
    "Performance Profiling",
    "Documentation Update",
    "Bug Triage",
    "Hardware Refresh",
];

const FOLDER_CATEGORIES: &[&str] = &[
    "Projects",
    "Teams",
    "Archive",
    "Clients",
    "Reports",
    "Vendors",
    "Personal",
    "Operations",
];

/// Seed an account with scale data according to `options`.
pub fn seed_scale_account(account: &mut AccountState, options: &ScaleSeedOptions) {
    account.seed_identity("Alice", "alice@example.com");
    let address_book_id = account.seed_address_book("Personal", true);
    let calendar_id = account.seed_calendar("Personal", true);

    // 1. Mailboxes
    let mut mailbox_ids = Vec::new();
    let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
    mailbox_ids.push(inbox.clone());
    mailbox_ids.push(account.seed_mailbox("Sent", Some(role::SENT)));
    mailbox_ids.push(account.seed_mailbox("Drafts", Some(role::DRAFTS)));
    mailbox_ids.push(account.seed_mailbox("Trash", Some(role::TRASH)));
    mailbox_ids.push(account.seed_mailbox("Archive", Some(role::ARCHIVE)));
    mailbox_ids.push(account.seed_mailbox("Junk", Some(role::JUNK)));

    let mut category_ids = Vec::new();
    for cat in FOLDER_CATEGORIES {
        if mailbox_ids.len() >= options.mailboxes {
            break;
        }
        let cid = account.seed_mailbox(cat, None);
        category_ids.push(cid.clone());
        mailbox_ids.push(cid);
    }

    let mut sub_idx = 1;
    while mailbox_ids.len() < options.mailboxes {
        let parent = if !category_ids.is_empty() {
            &category_ids[sub_idx % category_ids.len()]
        } else {
            &inbox
        };
        let sub_name = format!("Folder_{sub_idx}");
        let cid = account.seed_child_mailbox(&sub_name, None, parent);
        mailbox_ids.push(cid);
        sub_idx += 1;
    }

    // 2. Contacts
    for i in 0..options.contacts {
        let first = FIRST_NAMES[i % FIRST_NAMES.len()];
        let last = LAST_NAMES[(i * 3) % LAST_NAMES.len()];
        let domain = DOMAINS[(i * 2) % DOMAINS.len()];
        let email = format!(
            "{}.{}@{}",
            first.to_lowercase(),
            last.to_lowercase(),
            domain
        );
        let phone = format!(
            "+1-555-{:03}-{:04}",
            (i * 17) % 900 + 100,
            (i * 31) % 9000 + 1000
        );

        let card = ContactCard::new()
            .with_address_book_id(address_book_id.clone())
            .with_name(Name::new(format!("{first} {last}")).with_components([
                NameComponent::new("given", first),
                NameComponent::new("surname", last),
            ]))
            .with_email("work", ContactEmail::new(email))
            .with_phone("mobile", ContactPhone::new(phone))
            .with_title(
                "primary",
                Title::new(format!("Engineer Level {}", (i % 5) + 1)),
            )
            .with_organization("org", Organization::new(format!("{last} Corp")));

        let card_id = account.contact_cards.alloc_id();
        let mut card = card;
        card.id = Some(card_id.clone());
        card.uid = Some(format!("urn:uuid:{}", card_id.as_str()));
        account.contact_cards.seed_with_id(card_id, card);
    }

    // 3. Calendar Events
    for i in 0..options.events {
        let topic = TOPICS[i % TOPICS.len()];
        let hour = (9 + (i % 8)) as u32;
        let day = ((i / 8) % 28) + 1;
        let start = format!("2026-11-{day:02}T{hour:02}:00:00");
        let duration = if i % 3 == 0 { "PT1H" } else { "PT30M" };

        let mut event = CalendarEvent::simple(
            calendar_id.clone(),
            &format!("{topic} #{i}"),
            &start,
            duration,
        );
        event.description = Some(format!("Discussion agenda for {topic}."));

        // Recurrence for 60% of events
        if i % 5 != 0 {
            let freq = if i % 2 == 0 { "weekly" } else { "daily" };
            event = event
                .with_recurrence_rule(RecurrenceRule::new(freq).with_interval(1).with_count(10));

            // Override / exception for 20% of recurrent events
            if i % 3 == 0 {
                let override_start = format!("2026-11-{:02}T{hour:02}:00:00", day + 7);
                let override_patch = json!({
                    "title": format!("{topic} #{i} (Rescheduled)"),
                    "duration": "PT45M"
                });
                let mut overrides = BTreeMap::new();
                overrides.insert(override_start, override_patch);
                event.recurrence_overrides = Some(overrides);
            }
        }

        account.seed_calendar_event(event);
    }

    // 4. Emails
    let mut thread_roots: Vec<(Id, Id, String)> = Vec::new(); // (email_id, thread_id, subject)

    for i in 0..options.mails {
        let mbox_id = &mailbox_ids[i % mailbox_ids.len()];
        let sender_first = FIRST_NAMES[(i * 2) % FIRST_NAMES.len()];
        let sender_last = LAST_NAMES[(i * 5) % LAST_NAMES.len()];
        let domain = DOMAINS[(i * 3) % DOMAINS.len()];
        let sender_email = format!(
            "{}.{}@{}",
            sender_first.to_lowercase(),
            sender_last.to_lowercase(),
            domain
        );
        let sender_name = format!("{sender_first} {sender_last}");

        let is_reply = !thread_roots.is_empty() && (i % 3 != 0);

        let (subject, in_reply_to, parent_thread_id) = if is_reply {
            let root = &thread_roots[i % thread_roots.len()];
            (
                format!("Re: {}", root.2),
                Some(root.0.clone()),
                Some(root.1.clone()),
            )
        } else {
            let topic = TOPICS[i % TOPICS.len()];
            (format!("{topic}: Update #{i}"), None, None)
        };

        let day = ((i / 10) % 28) + 1;
        let hour = (i % 24) as u32;
        let received_at = format!("2026-11-{day:02}T{hour:02}:15:00Z");

        let shape = if i % 15 == 0 {
            "large"
        } else if i % 4 == 0 {
            "medium"
        } else {
            "small"
        };

        let text_body = format!(
            "Hello Alice,\n\nStatus report for {subject}.\nAll operations verified and completed.\n\nBest regards,\n{sender_name}"
        );

        let mut seed = EmailSeed::new(
            mbox_id.clone(),
            (sender_name.as_str(), sender_email.as_str()),
            &subject,
            &text_body,
            &received_at,
        );

        if let Some(ref parent_id) = in_reply_to {
            seed.headers
                .push(EmailHeader::new("In-Reply-To", format!("<{parent_id}>")));
            seed.headers
                .push(EmailHeader::new("References", format!("<{parent_id}>")));
        }

        if i % 2 == 0 {
            seed = seed.keyword(keyword::SEEN);
        }
        if i % 7 == 0 {
            seed = seed.keyword(keyword::FLAGGED);
        }

        if shape == "medium" {
            seed = seed.html_body();
        } else if shape == "large" {
            let dummy_pdf = format!(
                "%PDF-1.4\n1 0 obj << /Type /Catalog >> endobj\n% Attachment for {subject}\n%%EOF"
            )
            .into_bytes();
            let blob_id = account.add_blob("application/pdf", dummy_pdf);
            seed = seed.attachment(blob_id, &format!("document_{i}.pdf"), "application/pdf");
        }

        let email_id = account.seed_email(seed);

        if let Some(parent_t_id) = parent_thread_id {
            // Join parent thread
            if let Some(email) = account.emails.get_mut(&email_id) {
                let old_t_id = email.thread_id.take();
                email.thread_id = Some(parent_t_id.clone());
                if let Some(old_t) = old_t_id {
                    let _ = account.threads.transaction(|t| t.destroy(&old_t));
                }
            }
            if let Some(thread) = account.threads.get_mut(&parent_t_id) {
                thread.email_ids.push(email_id);
            }
        } else {
            // Register as thread root
            if let Some(email) = account.emails.get(&email_id)
                && let Some(ref t_id) = email.thread_id
            {
                thread_roots.push((email_id.clone(), t_id.clone(), subject.clone()));
            }
        }
    }
}

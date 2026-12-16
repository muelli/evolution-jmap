#!/usr/bin/perl
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The notify_external program of Cyrus server B in the two-server lab.
# Cyrus gives each iMIP message to notifyd as JSON on stdin. Stock Cyrus has no
# notifyd method that mails it, so this program sends it as an RFC 6047 mail
# through the local sendmail.

use strict;
use warnings;
use JSON::PP;
use MIME::Base64;
use POSIX qw(strftime);

my $text = do { local $/; <STDIN> };
my $msg = eval { decode_json($text) };
exit 0 unless $msg && $msg->{recipient} && $msg->{sender} && $msg->{ical};

my ($method) = $msg->{ical} =~ /^METHOD:(\S+)/m;
$method = uc($method || $msg->{method} || 'REQUEST');
my ($summary) = $msg->{ical} =~ /^SUMMARY:([^\r\n]*)/m;
$summary = 'Event' unless defined $summary;
my %what = (REPLY => 'Reply', CANCEL => 'Cancelled', COUNTER => 'Counter proposal');
my $subject = ($what{$method} || 'Invitation') . ": $summary";
my $id = sprintf('<imip-%d-%d@mail.b.test>', time, $$);
my $date = strftime('%a, %d %b %Y %H:%M:%S +0000', gmtime);
my $body = encode_base64($msg->{ical});

open(my $mail, '|-', '/usr/sbin/sendmail', '-oi', '-f', $msg->{sender}, $msg->{recipient})
  or exit 1;
print $mail <<"EOF";
From: <$msg->{sender}>
To: <$msg->{recipient}>
Subject: $subject
Date: $date
Message-ID: $id
MIME-Version: 1.0
Content-Type: text/calendar; charset=utf-8; method=$method
Content-Transfer-Encoding: base64

$body
EOF
close($mail) or exit 1;
exit 0;

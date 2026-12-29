// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Paged principal queries. This needs a newer `jmap-mock` than the one on crates.io.

use jmap_blocking::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::methods::QueryRequest;
use jmap_proto::principals::{Principal, PrincipalQueryFilter};

#[test]
fn principal_query_page_tells_that_the_server_has_more_matches() {
    let server = MockServer::builder().query_page_size(2).start();
    let account_id = server.account_id();
    let ids = server.with_account_mut(account_id.clone(), |account| {
        ["a", "b", "c"].map(|name| account.seed_principal(Principal::new(name)))
    });
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let request = |position| {
        QueryRequest::new(account_id.clone())
            .filter(PrincipalQueryFilter::default())
            .position(position)
            .calculate_total()
    };

    let first = client.principal_query_page(&request(0)).unwrap();
    assert_eq!(first.ids, ids[..2]);
    assert_eq!((first.total, first.limit), (Some(3), Some(2)));

    let second = client.principal_query_page(&request(2)).unwrap();
    assert_eq!(second.ids, ids[2..]);
}

// A partial unique index enforces uniqueness only among the rows its filter
// admits, so it does not make its fields unique across the table. With a
// plain index over the same fields, the fields get `filter_by_*` from the
// plain index but no `get_by_*`, which could match several rows.

#[derive(Debug, toasty::Model)]
#[index(owner, name)]
#[unique(owner, name, filter = "revoked_at IS NULL")]
struct Token {
    #[key]
    #[auto]
    id: uuid::Uuid,

    owner: i64,
    name: String,
    revoked_at: Option<i64>,
}

async fn lookups(db: &mut toasty::Db) {
    let _ = Token::filter_by_owner_and_name(1, "ci");
    let _ = Token::get_by_owner_and_name(db, 1, "ci").await;
}

fn main() {}

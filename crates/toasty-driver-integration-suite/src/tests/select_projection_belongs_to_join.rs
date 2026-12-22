//! `.select(...)` of a field read through `belongs_to` relations, which a
//! SQL database reads with a join in the query's own statement.

use crate::prelude::*;
use toasty::Db;
use toasty::stmt::{count_all, max};
use toasty_core::driver::Operation;
use toasty_core::stmt::JoinOp;

#[derive(Debug, toasty::Model)]
struct Author {
    #[key]
    #[auto]
    id: uuid::Uuid,

    name: String,

    rank: i64,
}

#[derive(Debug, toasty::Model)]
struct Post {
    #[key]
    #[auto]
    id: uuid::Uuid,

    title: String,

    #[index]
    author_id: uuid::Uuid,

    #[belongs_to(key = author_id, references = id)]
    author: toasty::Deferred<Author>,

    #[index]
    editor_id: Option<uuid::Uuid>,

    #[belongs_to(key = editor_id, references = id)]
    editor: toasty::Deferred<Option<Author>>,
}

#[derive(Debug, toasty::Model)]
struct Comment {
    #[key]
    #[auto]
    id: uuid::Uuid,

    body: String,

    #[index]
    post_id: uuid::Uuid,

    #[belongs_to(key = post_id, references = id)]
    post: toasty::Deferred<Post>,
}

/// | post  | author | editor |
/// |-------|--------|--------|
/// | alpha | ann    | bob    |
/// | beta  | ann    |        |
/// | gamma | bob    | ann    |
/// | delta | ann    |        |
///
/// Each post has one comment, whose body is the post's title.
async fn setup_posts(test: &mut Test) -> Result<Db> {
    let mut db = test.setup_db(models!(Author, Post, Comment)).await;

    let ann = Author::create().name("ann").rank(2).exec(&mut db).await?;
    let bob = Author::create().name("bob").rank(1).exec(&mut db).await?;

    for (title, author, editor) in [
        ("alpha", &ann, Some(&bob)),
        ("beta", &ann, None),
        ("gamma", &bob, Some(&ann)),
        ("delta", &ann, None),
    ] {
        let post = Post::create()
            .title(title)
            .author(author)
            .editor_id(editor.map(|editor| editor.id))
            .exec(&mut db)
            .await?;
        Comment::create()
            .body(title)
            .post(&post)
            .exec(&mut db)
            .await?;
    }

    test.log().clear();
    Ok(db)
}

/// The query ran as one SQL statement; returns the kinds of its joins.
#[track_caller]
fn one_statement_joins(test: &mut Test) -> Vec<&'static str> {
    let Operation::QuerySql(query_sql) = test.log().pop_op() else {
        panic!("expected a SQL query");
    };
    assert!(
        test.log().is_empty(),
        "more than one statement: {:#?}",
        test.log()
    );

    let select = query_sql.stmt.query_select_unwrap();
    select.source.as_table_unwrap().from[0]
        .joins
        .iter()
        .map(|join| match join.constraint {
            JoinOp::Inner(_) => "inner",
            JoinOp::Left(_) => "left",
        })
        .collect()
}

#[driver_test(requires(sql))]
pub async fn a_field_of_a_required_relation_is_read_with_an_inner_join(
    test: &mut Test,
) -> Result<()> {
    let mut db = setup_posts(test).await?;

    let rows: Vec<(String, String)> = Post::all()
        .select((Post::fields().title(), Post::fields().author().name()))
        .order_by(Post::fields().title().asc())
        .exec(&mut db)
        .await?;

    assert_eq!(
        rows,
        [
            ("alpha".to_string(), "ann".to_string()),
            ("beta".to_string(), "ann".to_string()),
            ("delta".to_string(), "ann".to_string()),
            ("gamma".to_string(), "bob".to_string()),
        ]
    );
    assert_eq!(one_statement_joins(test), ["inner"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn a_field_of_an_optional_relation_is_none_without_a_record(
    test: &mut Test,
) -> Result<()> {
    let mut db = setup_posts(test).await?;

    let rows: Vec<(String, Option<String>)> = Post::all()
        .select((
            Post::fields().title(),
            Post::fields().editor().name().nullable(),
        ))
        .order_by(Post::fields().title().asc())
        .exec(&mut db)
        .await?;

    assert_eq!(
        rows,
        [
            ("alpha".to_string(), Some("bob".to_string())),
            ("beta".to_string(), None),
            ("delta".to_string(), None),
            ("gamma".to_string(), Some("ann".to_string())),
        ]
    );
    assert_eq!(one_statement_joins(test), ["left"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn a_filtered_query_reads_a_related_field(test: &mut Test) -> Result<()> {
    let mut db = setup_posts(test).await?;

    let rows: Vec<String> = Post::filter(Post::fields().title().eq("gamma"))
        .select(Post::fields().author().name())
        .exec(&mut db)
        .await?;

    assert_eq!(rows, ["bob"]);
    assert_eq!(one_statement_joins(test), ["inner"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn a_relation_read_twice_is_joined_once(test: &mut Test) -> Result<()> {
    let mut db = setup_posts(test).await?;

    let rows: Vec<(String, i64)> = Post::filter(Post::fields().title().eq("alpha"))
        .select((
            Post::fields().author().name(),
            Post::fields().author().rank(),
        ))
        .exec(&mut db)
        .await?;

    assert_eq!(rows, [("ann".to_string(), 2)]);
    assert_eq!(one_statement_joins(test), ["inner"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn a_field_two_relations_away_is_read_with_two_joins(test: &mut Test) -> Result<()> {
    let mut db = setup_posts(test).await?;

    let rows: Vec<(String, String, Option<String>)> = Comment::all()
        .select((
            Comment::fields().body(),
            Comment::fields().post().author().name(),
            Comment::fields().post().editor().name().nullable(),
        ))
        .order_by(Comment::fields().body().asc())
        .exec(&mut db)
        .await?;

    assert_eq!(
        rows,
        [
            (
                "alpha".to_string(),
                "ann".to_string(),
                Some("bob".to_string())
            ),
            ("beta".to_string(), "ann".to_string(), None),
            ("delta".to_string(), "ann".to_string(), None),
            (
                "gamma".to_string(),
                "bob".to_string(),
                Some("ann".to_string())
            ),
        ]
    );
    // comment → post, post → author, post → editor
    assert_eq!(one_statement_joins(test), ["inner", "inner", "left"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn order_by_a_related_field(test: &mut Test) -> Result<()> {
    let mut db = setup_posts(test).await?;

    let rows: Vec<String> = Post::all()
        .select(Post::fields().title())
        .order_by((
            Post::fields().author().rank().asc(),
            Post::fields().title().asc(),
        ))
        .exec(&mut db)
        .await?;

    assert_eq!(rows, ["gamma", "alpha", "beta", "delta"]);
    assert_eq!(one_statement_joins(test), ["inner"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn group_by_a_field_of_a_required_relation(test: &mut Test) -> Result<()> {
    let mut db = setup_posts(test).await?;

    let rows: Vec<(String, u64, Option<String>)> = Post::all()
        .group_by(Post::fields().author().name())
        .select((
            Post::fields().author().name(),
            count_all(),
            max(Post::fields().title()),
        ))
        .order_by(count_all().desc())
        .exec(&mut db)
        .await?;

    assert_eq!(
        rows,
        [
            ("ann".to_string(), 3, Some("delta".to_string())),
            ("bob".to_string(), 1, Some("gamma".to_string())),
        ]
    );
    assert_eq!(one_statement_joins(test), ["inner"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn group_by_a_field_of_an_optional_relation(test: &mut Test) -> Result<()> {
    let mut db = setup_posts(test).await?;

    // The posts without an editor form their own group.
    let rows: Vec<(Option<String>, u64)> = Post::all()
        .group_by(Post::fields().editor().name().nullable())
        .select((Post::fields().editor().name().nullable(), count_all()))
        .order_by(Post::fields().editor().name().asc().nulls_last())
        .exec(&mut db)
        .await?;

    assert_eq!(
        rows,
        [
            (Some("ann".to_string()), 1),
            (Some("bob".to_string()), 1),
            (None, 2),
        ]
    );
    assert_eq!(one_statement_joins(test), ["left"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn having_on_a_group_of_a_related_field(test: &mut Test) -> Result<()> {
    let mut db = setup_posts(test).await?;

    let rows: Vec<String> = Comment::all()
        .group_by(Comment::fields().post().author().name())
        .having(count_all().gt(1_u64))
        .select(Comment::fields().post().author().name())
        .exec(&mut db)
        .await?;

    assert_eq!(rows, ["ann"]);
    assert_eq!(one_statement_joins(test), ["inner", "inner"]);
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, toasty::Embed)]
enum Standing {
    #[column(variant = 1)]
    Active,
    #[column(variant = 2)]
    Suspended,
}

#[derive(Debug, PartialEq, toasty::Embed)]
struct Address {
    city: String,
}

#[derive(Debug, PartialEq, toasty::Embed)]
enum Contact {
    #[column(variant = 1)]
    Email { address: String },
    #[column(variant = 2)]
    Phone { number: String },
    #[column(variant = 3)]
    Unlisted,
}

#[derive(Debug, toasty::Embed)]
struct Profile {
    headline: String,
    notes: toasty::Deferred<String>,
}

#[derive(Debug, toasty::Model)]
struct User {
    #[key]
    #[auto]
    id: uuid::Uuid,

    email: String,

    standing: Standing,

    address: Address,

    contact: Contact,

    profile: Profile,
}

#[derive(Debug, toasty::Model)]
struct Member {
    #[key]
    #[auto]
    id: uuid::Uuid,

    name: String,

    #[index]
    user_id: uuid::Uuid,

    #[belongs_to(key = user_id, references = id)]
    user: toasty::Deferred<User>,

    #[index]
    sponsor_id: Option<uuid::Uuid>,

    #[belongs_to(key = sponsor_id, references = id)]
    sponsor: toasty::Deferred<Option<User>>,
}

/// A member's name, then its sponsor's standing, contact and address.
type SponsorEmbeds = (String, Option<Standing>, Option<Contact>, Option<Address>);

/// | user | email   | standing  | city | contact          |
/// |------|---------|-----------|------|------------------|
/// | ann  | ann@ex  | Active    | Oslo | Email(ann@ex)    |
/// | bob  | bob@ex  | Suspended | Rome | Phone(555)       |
/// | cid  | cid@ex  | Active    | Oslo | Unlisted         |
///
/// | member | user | sponsor |
/// |--------|------|---------|
/// | m1     | ann  | bob     |
/// | m2     | bob  |         |
/// | m3     | cid  | ann     |
/// | m4     | ann  |         |
async fn setup_members(test: &mut Test) -> Result<Db> {
    let mut db = test.setup_db(models!(User, Member)).await;

    let mut users = Vec::new();
    for (name, standing, city, contact) in [
        (
            "ann",
            Standing::Active,
            "Oslo",
            Contact::Email {
                address: "ann@ex".to_string(),
            },
        ),
        (
            "bob",
            Standing::Suspended,
            "Rome",
            Contact::Phone {
                number: "555".to_string(),
            },
        ),
        ("cid", Standing::Active, "Oslo", Contact::Unlisted),
    ] {
        let user = User::create()
            .email(format!("{name}@ex"))
            .standing(standing)
            .address(Address {
                city: city.to_string(),
            })
            .contact(contact)
            .profile(Profile {
                headline: format!("{name}'s headline"),
                notes: format!("{name}'s notes").into(),
            })
            .exec(&mut db)
            .await?;
        users.push(user);
    }
    let [ann, bob, cid] = &users[..] else {
        unreachable!()
    };

    for (name, user, sponsor) in [
        ("m1", ann, Some(bob)),
        ("m2", bob, None),
        ("m3", cid, Some(ann)),
        ("m4", ann, None),
    ] {
        Member::create()
            .name(name)
            .user(user)
            .sponsor_id(sponsor.map(|sponsor| sponsor.id))
            .exec(&mut db)
            .await?;
    }

    test.log().clear();
    Ok(db)
}

#[driver_test(requires(sql))]
pub async fn a_unit_enum_of_a_required_relation_is_read_with_an_inner_join(
    test: &mut Test,
) -> Result<()> {
    let mut db = setup_members(test).await?;

    let rows: Vec<(String, String, Standing)> = Member::all()
        .select((
            Member::fields().name(),
            Member::fields().user().email(),
            Member::fields().user().standing(),
        ))
        .order_by(Member::fields().name().asc())
        .exec(&mut db)
        .await?;

    assert_eq!(
        rows,
        [
            ("m1".to_string(), "ann@ex".to_string(), Standing::Active),
            ("m2".to_string(), "bob@ex".to_string(), Standing::Suspended),
            ("m3".to_string(), "cid@ex".to_string(), Standing::Active),
            ("m4".to_string(), "ann@ex".to_string(), Standing::Active),
        ]
    );
    assert_eq!(one_statement_joins(test), ["inner"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn embeds_of_an_optional_relation_are_none_without_a_record(
    test: &mut Test,
) -> Result<()> {
    let mut db = setup_members(test).await?;

    let standing: toasty::stmt::Path<Member, Standing> =
        Member::fields().sponsor().standing().into();
    let contact: toasty::stmt::Path<Member, Contact> = Member::fields().sponsor().contact().into();
    let address: toasty::stmt::Path<Member, Address> = Member::fields().sponsor().address().into();
    let rows: Vec<SponsorEmbeds> = Member::all()
        .select((
            Member::fields().name(),
            standing.nullable(),
            contact.nullable(),
            address.nullable(),
        ))
        .order_by(Member::fields().name().asc())
        .exec(&mut db)
        .await?;

    let oslo = || Address {
        city: "Oslo".to_string(),
    };
    assert_eq!(
        rows,
        [
            (
                "m1".to_string(),
                Some(Standing::Suspended),
                Some(Contact::Phone {
                    number: "555".to_string()
                }),
                Some(Address {
                    city: "Rome".to_string()
                }),
            ),
            ("m2".to_string(), None, None, None),
            (
                "m3".to_string(),
                Some(Standing::Active),
                Some(Contact::Email {
                    address: "ann@ex".to_string()
                }),
                Some(oslo()),
            ),
            ("m4".to_string(), None, None, None),
        ]
    );
    assert_eq!(one_statement_joins(test), ["left"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn a_field_inside_an_embedded_struct_of_a_relation_is_joined(
    test: &mut Test,
) -> Result<()> {
    let mut db = setup_members(test).await?;

    let rows: Vec<(String, String)> = Member::all()
        .select((
            Member::fields().name(),
            Member::fields().user().address().city(),
        ))
        .order_by(Member::fields().name().asc())
        .exec(&mut db)
        .await?;

    assert_eq!(
        rows,
        [
            ("m1".to_string(), "Oslo".to_string()),
            ("m2".to_string(), "Rome".to_string()),
            ("m3".to_string(), "Oslo".to_string()),
            ("m4".to_string(), "Oslo".to_string()),
        ]
    );
    assert_eq!(one_statement_joins(test), ["inner"]);

    let rows: Vec<Address> = Member::filter(Member::fields().name().eq("m2"))
        .select(Member::fields().user().address())
        .exec(&mut db)
        .await?;

    assert_eq!(
        rows,
        [Address {
            city: "Rome".to_string()
        }]
    );
    assert_eq!(one_statement_joins(test), ["inner"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn a_data_enum_of_a_relation_is_read_with_a_join(test: &mut Test) -> Result<()> {
    let mut db = setup_members(test).await?;

    let rows: Vec<(String, Contact)> = Member::filter(Member::fields().name().ne("m4"))
        .select((Member::fields().name(), Member::fields().user().contact()))
        .order_by(Member::fields().name().asc())
        .exec(&mut db)
        .await?;

    assert_eq!(
        rows,
        [
            (
                "m1".to_string(),
                Contact::Email {
                    address: "ann@ex".to_string()
                }
            ),
            (
                "m2".to_string(),
                Contact::Phone {
                    number: "555".to_string()
                }
            ),
            ("m3".to_string(), Contact::Unlisted),
        ]
    );
    assert_eq!(one_statement_joins(test), ["inner"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn an_embed_with_a_deferred_field_keeps_its_own_statement(test: &mut Test) -> Result<()> {
    let mut db = setup_members(test).await?;

    let rows: Vec<Profile> = Member::filter(Member::fields().name().eq("m2"))
        .select(Member::fields().user().profile())
        .exec(&mut db)
        .await?;

    let [profile] = &rows[..] else {
        panic!("expected one row: {rows:#?}");
    };
    assert_eq!(profile.headline, "bob's headline");
    assert!(profile.notes.is_unloaded());
    assert!(test.log().len() > 1, "expected the user's own statement");
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn group_by_a_unit_enum_of_a_relation(test: &mut Test) -> Result<()> {
    let mut db = setup_members(test).await?;

    let mut rows: Vec<(Standing, u64)> = Member::all()
        .group_by(Member::fields().user().standing())
        .select((Member::fields().user().standing(), count_all()))
        .exec(&mut db)
        .await?;

    // The order of an enum's groups differs by backend.
    rows.sort();
    assert_eq!(rows, [(Standing::Active, 3), (Standing::Suspended, 1)]);
    assert_eq!(one_statement_joins(test), ["inner"]);

    let mut rows: Vec<(String, u64)> = Member::all()
        .group_by(Member::fields().user().address().city())
        .select((Member::fields().user().address().city(), count_all()))
        .exec(&mut db)
        .await?;

    rows.sort();
    assert_eq!(rows, [("Oslo".to_string(), 3), ("Rome".to_string(), 1)]);
    assert_eq!(one_statement_joins(test), ["inner"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn group_by_a_foreign_key_and_a_unit_enum_of_its_relation(test: &mut Test) -> Result<()> {
    let mut db = setup_members(test).await?;
    let ann = User::filter(User::fields().email().eq("ann@ex"))
        .get(&mut db)
        .await?;
    test.log().clear();

    let mut rows: Vec<(uuid::Uuid, Standing, u64)> = Member::all()
        .group_by((
            Member::fields().user_id(),
            Member::fields().user().standing(),
        ))
        .select((
            Member::fields().user_id(),
            Member::fields().user().standing(),
            count_all(),
        ))
        .exec(&mut db)
        .await?;

    assert_eq!(one_statement_joins(test), ["inner"]);
    assert!(rows.contains(&(ann.id, Standing::Active, 2)), "{rows:?}");
    rows.sort_by_key(|(_, standing, count)| (*standing, *count));
    let groups: Vec<_> = rows
        .iter()
        .map(|(_, standing, count)| (*standing, *count))
        .collect();
    assert_eq!(
        groups,
        [
            (Standing::Active, 1),
            (Standing::Active, 2),
            (Standing::Suspended, 1),
        ]
    );

    // Members without a sponsor form one group.
    let standing: toasty::stmt::Path<Member, Standing> =
        Member::fields().sponsor().standing().into();
    let rows: Vec<(Option<uuid::Uuid>, Option<Standing>, u64)> = Member::all()
        .group_by((Member::fields().sponsor_id(), standing.clone().nullable()))
        .select((
            Member::fields().sponsor_id(),
            standing.nullable(),
            count_all(),
        ))
        .exec(&mut db)
        .await?;

    assert_eq!(one_statement_joins(test), ["left"]);
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows.contains(&(None, None, 2)), "{rows:?}");
    assert!(
        rows.contains(&(Some(ann.id), Some(Standing::Active), 1)),
        "{rows:?}"
    );
    Ok(())
}

/// An included relation is loaded for all its parents at once, and its
/// ordering joins the related table in that statement.
#[driver_test(requires(sql))]
pub async fn an_include_is_ordered_by_a_related_field(test: &mut Test) -> Result<()> {
    #[derive(Debug, toasty::Model)]
    struct Shelf {
        #[key]
        id: i64,

        #[has_many]
        books: toasty::Deferred<Vec<Book>>,
    }

    #[derive(Debug, toasty::Model)]
    struct Reader {
        #[key]
        id: i64,

        name: String,
    }

    #[derive(Debug, toasty::Model)]
    struct Book {
        #[key]
        id: i64,

        #[index]
        shelf_id: i64,

        #[belongs_to(key = shelf_id, references = id)]
        shelf: toasty::Deferred<Shelf>,

        #[index]
        reader_id: Option<i64>,

        #[belongs_to(key = reader_id, references = id)]
        reader: toasty::Deferred<Option<Reader>>,
    }

    let mut db = test.setup_db(models!(Shelf, Reader, Book)).await;

    for id in [1, 2] {
        Shelf::create().id(id).exec(&mut db).await?;
    }
    for (id, name) in [(1, "cid"), (2, "ann"), (3, "bob")] {
        Reader::create().id(id).name(name).exec(&mut db).await?;
    }
    for (id, shelf_id, reader_id) in [
        (1, 1, None),
        (2, 1, Some(1)),
        (3, 1, Some(2)),
        (4, 2, Some(1)),
        (5, 2, Some(3)),
    ] {
        Book::create()
            .id(id)
            .shelf_id(shelf_id)
            .reader_id(reader_id)
            .exec(&mut db)
            .await?;
    }

    let by_reader = || {
        Shelf::fields()
            .books()
            .order_by(Book::fields().reader().name().asc().nulls_last())
    };
    let book_ids = |shelves: Vec<Shelf>| -> Vec<Vec<i64>> {
        shelves
            .iter()
            .map(|shelf| shelf.books.get().iter().map(|book| book.id).collect())
            .collect()
    };

    let shelves = Shelf::all()
        .include(by_reader())
        .order_by(Shelf::fields().id().asc())
        .exec(&mut db)
        .await?;
    assert_eq!(book_ids(shelves), [vec![3, 2, 1], vec![5, 4]]);

    // The limit applies to each shelf.
    let shelves = Shelf::all()
        .include(by_reader().limit(1))
        .order_by(Shelf::fields().id().asc())
        .exec(&mut db)
        .await?;
    assert_eq!(book_ids(shelves), [[3], [5]]);

    Ok(())
}

/// A related record's own `NULL`s decode as they do for the queried model,
/// apart from the `NULL`s of a record that is missing.
#[driver_test(requires(sql))]
pub async fn a_missing_record_is_told_apart_from_a_null_field(test: &mut Test) -> Result<()> {
    #[derive(Debug, PartialEq, toasty::Embed)]
    struct Card {
        label: Option<String>,
    }

    #[derive(Debug, toasty::Model)]
    struct Owner {
        #[key]
        id: i64,

        nickname: Option<String>,

        card: Card,
    }

    #[derive(Debug, toasty::Model)]
    struct Pet {
        #[key]
        id: i64,

        #[index]
        owner_id: Option<i64>,

        #[belongs_to(key = owner_id, references = id)]
        owner: toasty::Deferred<Option<Owner>>,
    }

    let mut db = test.setup_db(models!(Owner, Pet)).await;

    Owner::create()
        .id(1)
        .nickname("ann")
        .card(Card {
            label: Some("gold".to_string()),
        })
        .exec(&mut db)
        .await?;
    Owner::create()
        .id(2)
        .card(Card { label: None })
        .exec(&mut db)
        .await?;
    for (id, owner_id) in [(1, Some(1)), (2, Some(2)), (3, None)] {
        Pet::create()
            .id(id)
            .owner_id(owner_id)
            .exec(&mut db)
            .await?;
    }
    test.log().clear();

    // An embed is guarded by the joined record's key.
    let card: toasty::stmt::Path<Pet, Card> = Pet::fields().owner().card().into();
    let rows: Vec<(i64, Option<String>, Option<Card>)> = Pet::all()
        .select((
            Pet::fields().id(),
            Pet::fields().owner().nickname(),
            card.nullable(),
        ))
        .order_by(Pet::fields().id().asc())
        .exec(&mut db)
        .await?;
    assert_eq!(
        rows,
        [
            (
                1,
                Some("ann".to_string()),
                Some(Card {
                    label: Some("gold".to_string())
                })
            ),
            (2, None, Some(Card { label: None })),
            (3, None, None),
        ]
    );
    assert_eq!(one_statement_joins(test), ["left"]);

    // A nullable column reads `None` either way; the foreign key tells which.
    let mut rows: Vec<(Option<i64>, Option<String>, u64)> = Pet::all()
        .group_by((Pet::fields().owner_id(), Pet::fields().owner().nickname()))
        .select((
            Pet::fields().owner_id(),
            Pet::fields().owner().nickname(),
            count_all(),
        ))
        .exec(&mut db)
        .await?;
    rows.sort();
    assert_eq!(
        rows,
        [
            (None, None, 1),
            (Some(1), Some("ann".to_string()), 1),
            (Some(2), None, 1),
        ]
    );
    assert_eq!(one_statement_joins(test), ["left"]);

    Ok(())
}

/// A cursor is read from the query's own columns, so a page ordered by a
/// related record's field has none.
#[driver_test(requires(sql))]
pub async fn cursor_pagination_by_a_related_field_is_rejected(test: &mut Test) -> Result<()> {
    let mut db = test
        .setup_db(models!(Author, Post, Comment, User, Member))
        .await;
    test.log().clear();

    #[track_caller]
    fn assert_rejected<T>(result: Result<T>) {
        let Err(err) = result else {
            panic!("expected an unsupported_feature error");
        };
        assert!(err.is_unsupported_feature(), "unexpected error: {err}");
        assert!(err.to_string().contains("related record's field"), "{err}");
    }

    let by_author = Post::fields().author().name().asc();
    assert_rejected(
        Post::all()
            .order_by(by_author)
            .paginate(2)
            .exec(&mut db)
            .await,
    );

    // Two relations away, the second one optional.
    let by_editor = Comment::fields().post().editor().name().desc();
    assert_rejected(
        Comment::all()
            .order_by(by_editor)
            .paginate(2)
            .exec(&mut db)
            .await,
    );

    let standing: toasty::stmt::Path<Member, Standing> = Member::fields().user().standing().into();
    assert_rejected(
        Member::all()
            .order_by(standing.asc())
            .paginate(2)
            .exec(&mut db)
            .await,
    );

    let by_city = Member::fields().user().address().city().asc();
    assert_rejected(
        Member::all()
            .order_by(by_city)
            .paginate(2)
            .exec(&mut db)
            .await,
    );

    // Only a later item reads the related record.
    assert_rejected(
        Post::all()
            .order_by((
                Post::fields().title().asc(),
                Post::fields().author().name().asc(),
            ))
            .paginate(2)
            .exec(&mut db)
            .await,
    );

    assert!(test.log().is_empty());
    Ok(())
}

/// The queried model's own fields, embedded ones included, keep their cursor.
#[driver_test(requires(sql))]
pub async fn cursor_pagination_by_an_embedded_field_reads_every_page(
    test: &mut Test,
) -> Result<()> {
    let mut db = setup_members(test).await?;

    let mut page = User::all()
        .order_by(User::fields().profile().headline().desc())
        .paginate(2)
        .exec(&mut db)
        .await?;
    let mut emails: Vec<String> = page.items.iter().map(|user| user.email.clone()).collect();
    while let Some(next) = page.next(&mut db).await? {
        emails.extend(next.items.iter().map(|user| user.email.clone()));
        page = next;
    }

    assert_eq!(emails, ["cid@ex", "bob@ex", "ann@ex"]);
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn offset_pages_by_a_related_field_read_every_row_once(test: &mut Test) -> Result<()> {
    let mut db = setup_posts(test).await?;

    // The posts without an editor come last, in title order.
    for size in [1, 2, 3] {
        let mut titles = Vec::new();
        for page in 0..4 {
            let posts: Vec<Post> = Post::all()
                .order_by((
                    Post::fields().editor().name().asc().nulls_last(),
                    Post::fields().title().asc(),
                ))
                .limit(size)
                .offset(page * size)
                .exec(&mut db)
                .await?;
            assert!(posts.len() <= size);
            titles.extend(posts.into_iter().map(|post| post.title));
        }
        assert_eq!(titles, ["gamma", "alpha", "beta", "delta"], "size={size}");
    }

    Ok(())
}

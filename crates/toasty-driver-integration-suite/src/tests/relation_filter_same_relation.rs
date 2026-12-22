//! Tests for filters that put more than one condition on one related model, or
//! an `in_list` on a related model's field.
//!
//! Each condition on `belongs_to` field becomes `fk IN (SELECT pk FROM
//! parent WHERE …)`. Two of them joined by `AND` test the same parent row and
//! must both hold for it, whatever the shape of each condition.

use crate::prelude::*;

#[derive(Debug, PartialEq, toasty::Embed)]
enum Kind {
    #[column(variant = 1)]
    Admin,
    #[column(variant = 2)]
    Editor,
    #[column(variant = 3)]
    Viewer,
}

#[derive(Debug, toasty::Model)]
struct Company {
    #[key]
    #[auto]
    id: uuid::Uuid,

    name: String,

    archived: bool,

    vat: Option<String>,

    #[has_many]
    users: toasty::Deferred<Vec<User>>,
}

#[derive(Debug, toasty::Model)]
struct User {
    #[key]
    #[auto]
    id: uuid::Uuid,

    name: String,

    #[index]
    company_id: uuid::Uuid,

    #[belongs_to(key = company_id, references = id)]
    company: toasty::Deferred<Company>,

    #[has_many]
    user_roles: toasty::Deferred<Vec<UserRole>>,
}

#[derive(Debug, toasty::Model)]
struct Role {
    #[key]
    #[auto]
    id: uuid::Uuid,

    name: String,

    kind: Kind,

    #[has_many]
    user_roles: toasty::Deferred<Vec<UserRole>>,
}

#[derive(Debug, toasty::Model)]
struct UserRole {
    #[key]
    #[auto]
    id: uuid::Uuid,

    #[index]
    user_id: uuid::Uuid,

    #[belongs_to(key = user_id, references = id)]
    user: toasty::Deferred<User>,

    #[index]
    role_id: uuid::Uuid,

    #[belongs_to(key = role_id, references = id)]
    role: toasty::Deferred<Role>,
}

async fn setup_companies(t: &mut Test) -> Result<toasty::Db> {
    let mut db = t.setup_db(models!(Company, User)).await;

    for (company, archived, vat, user) in [
        ("acme", false, Some("PL1"), "alice"),
        ("bolt", false, None, "bob"),
        ("cork", true, Some("PL3"), "carol"),
        ("dent", true, None, "dave"),
    ] {
        let company = toasty::create!(Company {
            name: company,
            archived: archived,
            vat: vat.map(String::from),
        })
        .exec(&mut db)
        .await?;
        toasty::create!(User {
            name: user,
            company: &company
        })
        .exec(&mut db)
        .await?;
    }

    Ok(db)
}

fn user_names(users: &[User]) -> Vec<&str> {
    let mut names: Vec<_> = users.iter().map(|u| u.name.as_str()).collect();
    names.sort_unstable();
    names
}

/// Two conditions on one `belongs_to` relation joined by `AND` must both hold
/// on the same parent row.
#[driver_test(requires(sql))]
pub async fn and_of_two_conditions_on_belongs_to(t: &mut Test) -> Result<()> {
    let mut db = setup_companies(t).await?;

    let users: Vec<User> = User::filter(User::fields().company().archived().eq(false))
        .exec(&mut db)
        .await?;
    assert_eq!(user_names(&users), ["alice", "bob"]);

    let users: Vec<User> = User::filter(User::fields().company().vat().is_some())
        .exec(&mut db)
        .await?;
    assert_eq!(user_names(&users), ["alice", "carol"]);

    let users: Vec<User> = User::filter(
        User::fields()
            .company()
            .archived()
            .eq(false)
            .and(User::fields().company().vat().is_some()),
    )
    .exec(&mut db)
    .await?;
    assert_eq!(user_names(&users), ["alice"]);

    // The same, through two chained `.filter()` calls.
    let users: Vec<User> = User::filter(User::fields().company().vat().is_none())
        .filter(User::fields().company().archived().eq(true))
        .exec(&mut db)
        .await?;
    assert_eq!(user_names(&users), ["dave"]);

    Ok(())
}

/// Two equalities on one `belongs_to` relation, on different fields.
#[driver_test(requires(sql))]
pub async fn and_of_two_eq_on_belongs_to(t: &mut Test) -> Result<()> {
    let mut db = setup_companies(t).await?;

    let users: Vec<User> = User::filter(
        User::fields()
            .company()
            .archived()
            .eq(true)
            .and(User::fields().company().name().eq("cork")),
    )
    .exec(&mut db)
    .await?;
    assert_eq!(user_names(&users), ["carol"]);

    // No company is both archived and named "acme".
    let users: Vec<User> = User::filter(
        User::fields()
            .company()
            .archived()
            .eq(true)
            .and(User::fields().company().name().eq("acme")),
    )
    .exec(&mut db)
    .await?;
    assert_eq!(user_names(&users), Vec::<&str>::new());

    Ok(())
}

/// A condition on the relation `AND` a condition on the model's own field.
#[driver_test(requires(sql))]
pub async fn and_of_belongs_to_and_own_field(t: &mut Test) -> Result<()> {
    let mut db = setup_companies(t).await?;

    let users: Vec<User> = User::filter(
        User::fields()
            .company()
            .vat()
            .is_some()
            .and(User::fields().name().ne("alice")),
    )
    .exec(&mut db)
    .await?;
    assert_eq!(user_names(&users), ["carol"]);

    Ok(())
}

/// `in_list` on a plain field through a `belongs_to` relation, alone and
/// joined by `AND` to another condition on the same relation.
#[driver_test(requires(sql))]
pub async fn in_list_on_belongs_to_field(t: &mut Test) -> Result<()> {
    let mut db = setup_companies(t).await?;

    let users: Vec<User> = User::filter(User::fields().company().name().in_list(["acme", "cork"]))
        .exec(&mut db)
        .await?;
    assert_eq!(user_names(&users), ["alice", "carol"]);

    let users: Vec<User> = User::filter(
        User::fields()
            .company()
            .name()
            .in_list(["acme", "bolt", "cork"])
            .and(User::fields().company().archived().eq(false)),
    )
    .exec(&mut db)
    .await?;
    assert_eq!(user_names(&users), ["alice", "bob"]);

    Ok(())
}

async fn setup_roles(t: &mut Test) -> Result<toasty::Db> {
    let mut db = t.setup_db(models!(Company, User, Role, UserRole)).await;

    let company = toasty::create!(Company {
        name: "acme",
        archived: false,
    })
    .exec(&mut db)
    .await?;

    let admin = toasty::create!(Role {
        name: "admin",
        kind: Kind::Admin,
    })
    .exec(&mut db)
    .await?;
    let editor = toasty::create!(Role {
        name: "editor",
        kind: Kind::Editor,
    })
    .exec(&mut db)
    .await?;
    let viewer = toasty::create!(Role {
        name: "viewer",
        kind: Kind::Viewer,
    })
    .exec(&mut db)
    .await?;

    for (user, role) in [("alice", &admin), ("bob", &editor), ("carol", &viewer)] {
        let user = toasty::create!(User {
            name: user,
            company: &company
        })
        .exec(&mut db)
        .await?;
        toasty::create!(UserRole {
            user: &user,
            role: role
        })
        .exec(&mut db)
        .await?;
    }

    Ok(db)
}

/// `in_list` on an enum field through a `belongs_to` relation, next to the
/// `OR` of one `eq` per value, which selects the same rows.
#[driver_test(requires(sql))]
pub async fn in_list_on_belongs_to_enum(t: &mut Test) -> Result<()> {
    let mut db = setup_roles(t).await?;

    let by_or: Vec<UserRole> = UserRole::filter(
        UserRole::fields()
            .role()
            .kind()
            .eq(Kind::Admin)
            .or(UserRole::fields().role().kind().eq(Kind::Editor)),
    )
    .exec(&mut db)
    .await?;
    assert_eq!(by_or.len(), 2);

    let by_list: Vec<UserRole> = UserRole::filter(
        UserRole::fields()
            .role()
            .kind()
            .in_list([Kind::Admin, Kind::Editor]),
    )
    .exec(&mut db)
    .await?;
    assert_eq!(by_list.len(), 2);

    let by_name: Vec<UserRole> = UserRole::filter(
        UserRole::fields()
            .role()
            .name()
            .in_list(["admin", "editor"]),
    )
    .exec(&mut db)
    .await?;
    assert_eq!(by_name.len(), 2);

    Ok(())
}

/// A filter on users through the join model to roles, with `in_list` on the
/// role's enum field, and the `OR` form beside it.
#[driver_test(requires(sql))]
pub async fn in_list_on_enum_through_join_model(t: &mut Test) -> Result<()> {
    let mut db = setup_roles(t).await?;

    let users: Vec<User> = User::filter(
        User::fields().user_roles().any(
            UserRole::fields()
                .role()
                .kind()
                .eq(Kind::Admin)
                .or(UserRole::fields().role().kind().eq(Kind::Viewer)),
        ),
    )
    .exec(&mut db)
    .await?;
    assert_eq!(user_names(&users), ["alice", "carol"]);

    let users: Vec<User> = User::filter(
        User::fields().user_roles().any(
            UserRole::fields()
                .role()
                .kind()
                .in_list([Kind::Admin, Kind::Viewer]),
        ),
    )
    .exec(&mut db)
    .await?;
    assert_eq!(user_names(&users), ["alice", "carol"]);

    // With a second condition on the user's company.
    let users: Vec<User> = User::filter(
        User::fields()
            .user_roles()
            .any(
                UserRole::fields()
                    .role()
                    .kind()
                    .in_list([Kind::Admin, Kind::Editor]),
            )
            .and(User::fields().company().archived().eq(false)),
    )
    .exec(&mut db)
    .await?;
    assert_eq!(user_names(&users), ["alice", "bob"]);

    Ok(())
}

/// `is_none`, `starts_with`, `between` and a negated `in_list` through a
/// `belongs_to` relation test the related row.
#[driver_test(requires(sql))]
pub async fn other_predicates_on_belongs_to_field(t: &mut Test) -> Result<()> {
    let mut db = setup_companies(t).await?;

    let users: Vec<User> = User::filter(User::fields().company().vat().is_none())
        .exec(&mut db)
        .await?;
    assert_eq!(user_names(&users), ["bob", "dave"]);

    let users: Vec<User> = User::filter(User::fields().company().name().starts_with("c"))
        .exec(&mut db)
        .await?;
    assert_eq!(user_names(&users), ["carol"]);

    let users: Vec<User> = User::filter(User::fields().company().name().between("b", "d"))
        .exec(&mut db)
        .await?;
    assert_eq!(user_names(&users), ["bob", "carol"]);

    let users: Vec<User> = User::filter(
        User::fields()
            .company()
            .name()
            .in_list(["acme", "bolt"])
            .not(),
    )
    .exec(&mut db)
    .await?;
    assert_eq!(user_names(&users), ["carol", "dave"]);

    Ok(())
}

/// A filter through a relation that no rewrite lifts is an error, never an
/// empty result: a relation field has no column of its own.
#[driver_test(requires(and(sql, vec_scalar)))]
pub async fn unsupported_relation_predicate_is_an_error(t: &mut Test) -> Result<()> {
    #[derive(Debug, toasty::Model)]
    struct Team {
        #[key]
        #[auto]
        id: uuid::Uuid,

        tags: Vec<String>,

        #[has_many]
        members: toasty::Deferred<Vec<Member>>,
    }

    #[derive(Debug, toasty::Model)]
    struct Member {
        #[key]
        #[auto]
        id: uuid::Uuid,

        #[index]
        team_id: uuid::Uuid,

        #[belongs_to(key = team_id, references = id)]
        team: toasty::Deferred<Team>,
    }

    let mut db = t.setup_db(models!(Team, Member)).await;

    let team = toasty::create!(Team {
        tags: vec!["red".to_string()]
    })
    .exec(&mut db)
    .await?;
    toasty::create!(Member { team: &team })
        .exec(&mut db)
        .await?;

    let error = Member::filter(Member::fields().team().tags().contains("red"))
        .exec(&mut db)
        .await
        .unwrap_err();
    assert!(error.is_unsupported_feature(), "unexpected error: {error}");

    let error = Member::filter(Member::fields().team().tags().len().eq(1))
        .exec(&mut db)
        .await
        .unwrap_err();
    assert!(error.is_unsupported_feature(), "unexpected error: {error}");

    // Through `.in_query()`, the same condition selects the member.
    let members: Vec<Member> = Member::filter(
        Member::fields()
            .team()
            .in_query(Team::filter(Team::fields().tags().contains("red"))),
    )
    .exec(&mut db)
    .await?;
    assert_eq!(members.len(), 1);

    Ok(())
}

/// `is_some` through an optional `belongs_to` selects only the rows whose
/// related record has the value, and `is_none` every other row, a row without
/// a related record among them.
#[driver_test(requires(sql))]
pub async fn is_some_through_optional_belongs_to(t: &mut Test) -> Result<()> {
    #[derive(Debug, toasty::Model)]
    struct Team {
        #[key]
        #[auto]
        id: uuid::Uuid,

        motto: Option<String>,

        #[has_many]
        players: toasty::Deferred<Vec<Player>>,
    }

    #[derive(Debug, toasty::Model)]
    struct Player {
        #[key]
        #[auto]
        id: uuid::Uuid,

        name: String,

        #[index]
        team_id: Option<uuid::Uuid>,

        #[belongs_to(key = team_id, references = id)]
        team: toasty::Deferred<Option<Team>>,
    }

    let mut db = t.setup_db(models!(Team, Player)).await;

    let team = toasty::create!(Team {
        motto: "onwards".to_string()
    })
    .exec(&mut db)
    .await?;
    toasty::create!(Player {
        name: "member",
        team: &team
    })
    .exec(&mut db)
    .await?;
    toasty::create!(Player { name: "free agent" })
        .exec(&mut db)
        .await?;

    let players: Vec<Player> = Player::filter(Player::fields().team().motto().is_some())
        .exec(&mut db)
        .await?;
    assert_eq!(
        players.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["member"]
    );

    let players: Vec<Player> = Player::filter(Player::fields().team().motto().is_none())
        .exec(&mut db)
        .await?;
    assert_eq!(
        players.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["free agent"]
    );

    Ok(())
}

/// Every predicate on a field of an optional `belongs_to`, next to a row whose
/// foreign key is NULL. An explicit negation is true for the row without a
/// related record, and so is `is_none`: a value reached through an absent
/// record is absent. That row matches neither `is_some` nor `is_none().not()`.
#[driver_test(requires(sql))]
pub async fn predicates_on_optional_belongs_to_field(t: &mut Test) -> Result<()> {
    #[derive(Debug, toasty::Model)]
    struct Team {
        #[key]
        #[auto]
        id: uuid::Uuid,

        motto: Option<String>,

        #[has_many]
        players: toasty::Deferred<Vec<Player>>,
    }

    #[derive(Debug, toasty::Model)]
    struct Player {
        #[key]
        #[auto]
        id: uuid::Uuid,

        name: String,

        #[index]
        team_id: Option<uuid::Uuid>,

        #[belongs_to(key = team_id, references = id)]
        team: toasty::Deferred<Option<Team>>,
    }

    let mut db = t.setup_db(models!(Team, Player)).await;

    for (name, motto) in [
        ("motto", Some("onwards")),
        ("empty motto", Some("")),
        ("no motto", None),
    ] {
        let team = toasty::create!(Team {
            motto: motto.map(String::from)
        })
        .exec(&mut db)
        .await?;
        toasty::create!(Player {
            name: name,
            team: &team
        })
        .exec(&mut db)
        .await?;
    }
    toasty::create!(Player { name: "no team" })
        .exec(&mut db)
        .await?;

    let motto = || Player::fields().team().motto();
    let onwards = || [Some("onwards".to_string())];

    for (shape, filter, expected) in [
        ("eq", motto().eq(""), &["empty motto"][..]),
        // `<>` compares the related record's value: without one, or with a
        // NULL value, there is nothing to compare.
        ("ne", motto().ne(""), &["motto"]),
        (
            "eq.not",
            motto().eq("").not(),
            &["motto", "no motto", "no team"],
        ),
        (
            "like.not",
            motto().like("on%").not(),
            &["empty motto", "no motto", "no team"],
        ),
        ("in_list", motto().in_list(onwards()), &["motto"]),
        (
            "in_list.not",
            motto().in_list(onwards()).not(),
            &["empty motto", "no motto", "no team"],
        ),
        ("is_some", motto().is_some(), &["empty motto", "motto"]),
        ("is_none", motto().is_none(), &["no motto", "no team"]),
        (
            "is_none.not",
            motto().is_none().not(),
            &["empty motto", "motto"],
        ),
        (
            "is_some.not",
            motto().is_some().not(),
            &["no motto", "no team"],
        ),
        // A null check on the key adds no row to `is_none`.
        (
            "is_none or no key",
            motto().is_none().or(Player::fields().team_id().is_none()),
            &["no motto", "no team"],
        ),
    ] {
        let players: Vec<Player> = Player::filter(filter).exec(&mut db).await?;
        let mut names: Vec<_> = players.iter().map(|p| p.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, expected, "{shape}");
    }

    Ok(())
}

/// `is_some` and `is_none` split the rows through two optional relations, with
/// the record absent at either one.
#[driver_test(requires(sql))]
pub async fn null_checks_through_two_optional_relations(t: &mut Test) -> Result<()> {
    #[derive(Debug, toasty::Model)]
    struct Club {
        #[key]
        #[auto]
        id: uuid::Uuid,

        motto: Option<String>,

        #[has_many]
        teams: toasty::Deferred<Vec<Team>>,
    }

    #[derive(Debug, toasty::Model)]
    struct Team {
        #[key]
        #[auto]
        id: uuid::Uuid,

        #[index]
        club_id: Option<uuid::Uuid>,

        #[belongs_to(key = club_id, references = id)]
        club: toasty::Deferred<Option<Club>>,

        #[has_many]
        players: toasty::Deferred<Vec<Player>>,
    }

    #[derive(Debug, toasty::Model)]
    struct Player {
        #[key]
        #[auto]
        id: uuid::Uuid,

        name: String,

        #[index]
        team_id: Option<uuid::Uuid>,

        #[belongs_to(key = team_id, references = id)]
        team: toasty::Deferred<Option<Team>>,
    }

    let mut db = t.setup_db(models!(Club, Team, Player)).await;

    let loud = toasty::create!(Club {
        motto: "up".to_string()
    })
    .exec(&mut db)
    .await?;
    let quiet = toasty::create!(Club {}).exec(&mut db).await?;
    for (name, club) in [
        ("club with motto", Some(&loud)),
        ("club without motto", Some(&quiet)),
        ("team without club", None),
    ] {
        let mut team = Team::create();
        if let Some(club) = club {
            team = team.club(club);
        }
        let team = team.exec(&mut db).await?;
        toasty::create!(Player {
            name: name,
            team: &team
        })
        .exec(&mut db)
        .await?;
    }
    toasty::create!(Player { name: "no team" })
        .exec(&mut db)
        .await?;

    let motto = || Player::fields().team().club().motto();
    let with = &["club with motto"][..];
    let without = &["club without motto", "no team", "team without club"][..];

    for (shape, filter, expected) in [
        ("is_some", motto().is_some(), with),
        ("is_none", motto().is_none(), without),
        ("is_some.not", motto().is_some().not(), without),
        ("is_none.not", motto().is_none().not(), with),
    ] {
        let players: Vec<Player> = Player::filter(filter).exec(&mut db).await?;
        let mut names: Vec<_> = players.iter().map(|p| p.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, expected, "{shape}");
    }

    Ok(())
}

/// Through an optional `has_one`, as through an optional `belongs_to`, a row
/// without a related record matches `is_none` and not `is_some`.
#[driver_test(requires(sql))]
pub async fn null_checks_through_optional_has_one(t: &mut Test) -> Result<()> {
    #[derive(Debug, toasty::Model)]
    struct User {
        #[key]
        #[auto]
        id: uuid::Uuid,

        name: String,

        #[has_one]
        profile: toasty::Deferred<Option<Profile>>,
    }

    #[derive(Debug, toasty::Model)]
    struct Profile {
        #[key]
        #[auto]
        id: uuid::Uuid,

        bio: Option<String>,

        #[unique]
        user_id: Option<uuid::Uuid>,

        #[belongs_to(key = user_id, references = id)]
        user: toasty::Deferred<Option<User>>,
    }

    let mut db = t.setup_db(models!(User, Profile)).await;

    for (name, profile) in [
        ("bio", Some(Some("hi"))),
        ("blank", Some(None)),
        ("no profile", None),
    ] {
        let user = toasty::create!(User { name: name }).exec(&mut db).await?;
        if let Some(bio) = profile {
            toasty::create!(Profile {
                bio: bio.map(String::from),
                user: &user
            })
            .exec(&mut db)
            .await?;
        }
    }
    // A profile of no user leaves a NULL among the keys the filter reads.
    toasty::create!(Profile {
        bio: "nobody's".to_string()
    })
    .exec(&mut db)
    .await?;

    let bio = || User::fields().profile().bio();

    for (shape, filter, expected) in [
        ("is_some", bio().is_some(), &["bio"][..]),
        ("is_none", bio().is_none(), &["blank", "no profile"]),
        (
            "is_some.not",
            bio().is_some().not(),
            &["blank", "no profile"],
        ),
        ("is_none.not", bio().is_none().not(), &["bio"]),
    ] {
        let users: Vec<User> = User::filter(filter).exec(&mut db).await?;
        let mut names: Vec<_> = users.iter().map(|u| u.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, expected, "{shape}");
    }

    Ok(())
}

/// Through a `belongs_to` inside an embedded type, a row without a related
/// record matches `is_none` and an explicit negation, and not `is_some`.
#[driver_test(requires(sql))]
pub async fn null_checks_through_belongs_to_in_embedded_struct(t: &mut Test) -> Result<()> {
    #[derive(Debug, toasty::Model)]
    struct Author {
        #[key]
        #[auto]
        id: uuid::Uuid,

        nick: Option<String>,
    }

    #[derive(Debug, toasty::Embed)]
    struct Attribution {
        author_id: Option<uuid::Uuid>,

        #[belongs_to(key = author_id)]
        author: toasty::Deferred<Option<Author>>,
    }

    #[derive(Debug, toasty::Model)]
    struct Post {
        #[key]
        #[auto]
        id: uuid::Uuid,

        title: String,

        attribution: Attribution,
    }

    let mut db = t.setup_db(models!(Author, Post)).await;

    let named = toasty::create!(Author {
        nick: "n".to_string()
    })
    .exec(&mut db)
    .await?;
    let plain = toasty::create!(Author {}).exec(&mut db).await?;
    for (title, author_id) in [
        ("named", Some(named.id)),
        ("plain", Some(plain.id)),
        ("free", None),
    ] {
        toasty::create!(Post {
            title: title,
            attribution: Attribution {
                author_id,
                author: toasty::Deferred::default(),
            },
        })
        .exec(&mut db)
        .await?;
    }

    let nick = || Post::fields().attribution().author().nick();

    for (shape, filter, expected) in [
        ("is_some", nick().is_some(), &["named"][..]),
        ("is_none", nick().is_none(), &["free", "plain"]),
        ("is_some.not", nick().is_some().not(), &["free", "plain"]),
        ("is_none.not", nick().is_none().not(), &["named"]),
        ("eq.not", nick().eq("n").not(), &["free", "plain"]),
    ] {
        let posts: Vec<Post> = Post::filter(filter).exec(&mut db).await?;
        let mut titles: Vec<_> = posts.iter().map(|p| p.title.as_str()).collect();
        titles.sort_unstable();
        assert_eq!(titles, expected, "{shape}");
    }

    Ok(())
}

/// `is_none` and `is_some` through an optional relation select the same rows in
/// a projection, in the filter of an update and inside `any` as they do in the
/// filter of a query.
#[driver_test(requires(sql))]
pub async fn null_checks_through_optional_belongs_to_elsewhere(t: &mut Test) -> Result<()> {
    #[derive(Debug, toasty::Model)]
    struct Sponsor {
        #[key]
        #[auto]
        id: uuid::Uuid,

        motto: Option<String>,

        #[has_many]
        players: toasty::Deferred<Vec<Player>>,
    }

    #[derive(Debug, toasty::Model)]
    struct Team {
        #[key]
        #[auto]
        id: uuid::Uuid,

        name: String,

        #[has_many]
        players: toasty::Deferred<Vec<Player>>,
    }

    #[derive(Debug, toasty::Model)]
    struct Player {
        #[key]
        #[auto]
        id: uuid::Uuid,

        name: String,

        #[index]
        team_id: uuid::Uuid,

        #[belongs_to(key = team_id, references = id)]
        team: toasty::Deferred<Team>,

        #[index]
        sponsor_id: Option<uuid::Uuid>,

        #[belongs_to(key = sponsor_id, references = id)]
        sponsor: toasty::Deferred<Option<Sponsor>>,
    }

    let mut db = t.setup_db(models!(Sponsor, Team, Player)).await;

    let loud = toasty::create!(Sponsor {
        motto: "up".to_string()
    })
    .exec(&mut db)
    .await?;
    let quiet = toasty::create!(Sponsor {}).exec(&mut db).await?;
    for (team, players) in [
        ("backed", &[("motto", Some(&loud))][..]),
        ("quiet", &[("no motto", Some(&quiet))]),
        ("alone", &[("no sponsor", None)]),
    ] {
        let team = toasty::create!(Team { name: team }).exec(&mut db).await?;
        for (name, sponsor) in players {
            let mut player = Player::create().name(*name).team(&team);
            if let Some(sponsor) = sponsor {
                player = player.sponsor(*sponsor);
            }
            player.exec(&mut db).await?;
        }
    }

    let motto = || Player::fields().sponsor().motto();

    let rows: Vec<(String, bool, bool)> = Player::all()
        .select((
            Player::fields().name(),
            motto().is_none(),
            motto().is_some(),
        ))
        .order_by(Player::fields().name().asc())
        .exec(&mut db)
        .await?;
    assert_eq!(
        rows,
        [
            ("motto".to_string(), false, true),
            ("no motto".to_string(), true, false),
            ("no sponsor".to_string(), true, false),
        ]
    );

    for (shape, filter, expected) in [
        ("any is_none", motto().is_none(), &["alone", "quiet"][..]),
        ("any is_some", motto().is_some(), &["backed"]),
    ] {
        let teams: Vec<Team> = Team::filter(Team::fields().players().any(filter))
            .exec(&mut db)
            .await?;
        let mut names: Vec<_> = teams.iter().map(|t| t.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, expected, "{shape}");
    }

    let count = Player::filter(motto().is_some())
        .update()
        .name("backed")
        .affected_count()
        .exec(&mut db)
        .await?;
    assert_eq!(count, 1);

    let count = Player::filter(motto().is_none())
        .update()
        .name("unbacked")
        .affected_count()
        .exec(&mut db)
        .await?;
    assert_eq!(count, 2);

    let players: Vec<Player> = Player::all().exec(&mut db).await?;
    let mut names: Vec<_> = players.iter().map(|p| p.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["backed", "unbacked", "unbacked"]);

    Ok(())
}

use laravel::errors::Status;
use serde::Serialize;
use serde_json::{Value, json};

use crate::models::HoldStatus;

/// Why a hold, an adjustment or a product was refused. Its `Display` is for the developer, and
/// says what to do next in code; [`message`](Self::message) is for the people the application
/// serves, in plain words, and [`code`](Self::code) names it for a client.
///
/// The package's async calls return a `laravel::Error` that carries it. Returned from a handler
/// with `?`, a conflict with the stock or the catalogue as it is (too few left, a SKU taken)
/// answers `409`, another organization's variant `404`, an argument that's wrong `422`, and a
/// setting that's wrong `500`. A request
/// that expects JSON gets `{"message": .., "error": .., ..}`: the plain message, the code, and
/// the refusal's fields, such as `available` and `requested`, and the developer's message is
/// logged at `debug`. [`InventoryError`] checks which it is, and [`Error::from_laravel`] gets it
/// back to match on its fields:
///
/// ```no_run
/// use laravel_inventory::prelude::*;
///
/// # async fn example(variant: Variant, cart: impl HoldsStock) -> laravel::Result<()> {
/// match cart.hold(&variant, 2).await {
///     Ok(hold) => { /* show it in the cart */ }
///     Err(error) if error.is_not_enough_stock() => { /* say how many are left */ }
///     Err(error) => return Err(error),
/// }
/// # Ok(()) }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Status, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Error {
    /// A hold or a sale needs more than the variant has available: on hand less what is held.
    /// Nothing changed.
    #[error(
        "Variant {variant_id} has {available} available and this needs {requested}, so nothing changed: check variant.stock().await?.can_hold({requested}) first, or allow backorders with Inventory::settings(&variant).allow_backorder(true)"
    )]
    #[status(409)]
    NotEnoughStock {
        variant_id: i64,
        available: i64,
        requested: i64,
    },

    /// The variant or its product isn't `Active`. Nothing was held.
    #[error(
        "Variant {variant_id} isn't on sale, so nothing was held: make it and its product Active with .update().status(ProductStatus::Active), or check variant.on_sale() first"
    )]
    #[status(409)]
    NotForSale { variant_id: i64 },

    /// An organization is current, and the product or variant is another's: as far as this
    /// organization knows, it doesn't exist. Nothing changed.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(id: i64, cart: impl HoldsStock) -> laravel::Result<()> {
    /// // Plain Variant::find isn't scoped (Variant::scoped().find is), so a variant id from a
    /// // request may be another organization's.
    /// let variant = Variant::find(id).await?.ok_or_else(|| laravel::Error::msg("no variant"))?;
    /// match cart.hold(&variant, 1).await {
    ///     Err(error) if error.is_not_in_organization() => { /* answer 404 */ }
    ///     result => { result?; }
    /// }
    /// # Ok(()) }
    /// ```
    #[error(
        "Product {product_id} is another organization's, so nothing changed: load the current one's, such as with Variant::scoped().find(id) or Variant::find_by_sku(..), or call this with no organization current"
    )]
    #[status(404)]
    NotInOrganization { product_id: i64 },

    /// The hold was released, expired or committed already. Nothing changed.
    #[error(
        "Hold {hold_id} is {status:?} already, so nothing changed: only an Active hold can be released or committed, so hold again with owner.hold(..)"
    )]
    #[status(409)]
    HoldNotActive { hold_id: i64, status: HoldStatus },

    /// The hold's time ran out before it was committed. Nothing was sold.
    #[error(
        "Hold {hold_id} ran out of time, so nothing was sold: hold the stock again with owner.hold(..), then commit"
    )]
    #[status(409)]
    HoldExpired { hold_id: i64 },

    /// The hold was moved to another owner by
    /// [`transfer_holds_to`](crate::HoldsStock::transfer_holds_to)
    /// after this value of it was read, such as a cart's to its order at checkout: it's the
    /// other owner's to release or commit now. Nothing changed.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(hold: Hold) -> laravel::Result<()> {
    /// match hold.release().await {
    ///     Err(error) if error.is_hold_moved() => { /* the cart checked out: the order keeps it */ }
    ///     result => { result?; }
    /// }
    /// # Ok(()) }
    /// ```
    #[error(
        "Hold {hold_id} was moved to another owner by owner.transfer_holds_to(..) after it was read, so nothing changed: read the hold again with owner.hold_of(&variant)"
    )]
    #[status(409)]
    HoldMoved { hold_id: i64 },

    /// An adjustment would leave less on hand than the holds keep. Nothing changed.
    #[error(
        "Variant {variant_id} has {held} held, and this would leave {on_hand_after} on hand, so nothing changed: release holds first, or allow backorders with Inventory::settings(&variant).allow_backorder(true)"
    )]
    #[status(409)]
    BelowHeld {
        variant_id: i64,
        held: i64,
        on_hand_after: i64,
    },

    /// An adjustment of the variant with this key was made already, with another reason or
    /// quantity. Nothing changed: the same adjustment again returns the first's movement.
    ///
    /// ```no_run
    /// use laravel_inventory::prelude::*;
    ///
    /// # async fn example(variant: Variant) -> laravel::Result<()> {
    /// Inventory::restock(&variant, 24).key("PO-1042").await?;
    /// let reused = Inventory::restock(&variant, 30).key("PO-1042").await.unwrap_err();
    /// assert!(reused.is_key_reused());
    /// # Ok(()) }
    /// ```
    #[error(
        "The key `{key}` made another adjustment of this variant, with another reason or quantity, so nothing changed: give each adjustment its own key"
    )]
    #[status(409)]
    KeyReused { key: String },

    /// Another product in the organization has the handle given with `.handle(..)`. A default
    /// handle takes the next free one, such as `tee-2`, instead.
    #[error(
        "Another product has the handle `{handle}`, so nothing was saved: pass another .handle(..)"
    )]
    #[status(409)]
    HandleTaken { handle: String },

    /// Another variant in the organization has the SKU.
    #[error(
        "Another variant has the SKU `{sku}`, so nothing was saved: give this one its own, or a different prefix with .sku(..)"
    )]
    #[status(409)]
    SkuTaken { sku: String },

    /// The options make more variants than a product can have.
    #[error(
        "These options make {variants} variants, and a product has at most {most}, so nothing was saved: split it into products, or use fewer values"
    )]
    #[status(422)]
    TooManyVariants { variants: u64, most: u64 },

    /// An argument isn't one the call can take. `reason` says what to fix in a customer's
    /// words, such as "A quantity can't be over 1,000,000,000.", and is the `message` a JSON
    /// client gets; `message` says it for the developer, naming the call.
    ///
    /// ```
    /// use laravel_inventory::Error;
    ///
    /// let error = Error::Invalid {
    ///     reason: "A quantity must be 1 or more.".into(),
    ///     message: "An adjustment of 0 changes nothing: give a quantity of 1 or more".into(),
    /// };
    /// assert_eq!(error.message(), "A quantity must be 1 or more.");
    /// ```
    #[error("{message}")]
    #[status(422)]
    Invalid {
        #[serde(skip)]
        reason: String,
        message: String,
    },

    /// A setting isn't one the package can work with, as `message` says.
    #[error("{setting} {message}")]
    #[status(500)]
    Config { setting: String, message: String },

    /// Money was refused by laravel-currency, as its message says.
    #[error(transparent)]
    #[status(422)]
    #[serde(skip)]
    Money(#[from] laravel_currency::Error),
}

impl Error {
    /// The error of a setting that's wrong, as `message` says.
    pub(crate) fn config(setting: &str, message: impl Into<String>) -> Self {
        Self::Config {
            setting: setting.to_owned(),
            message: message.into(),
        }
    }

    /// The error of an argument that's wrong: `reason` for the customer, `message` for the
    /// developer.
    pub(crate) fn invalid(reason: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Invalid {
            reason: reason.into(),
            message: message.into(),
        }
    }

    /// What to tell the people the application serves, such as a customer through a JSON API, in
    /// plain words: no code, unlike the developer's `Display`. It's the `message` a JSON client
    /// gets.
    ///
    /// ```
    /// use laravel_inventory::Error;
    ///
    /// let short = Error::NotEnoughStock { variant_id: 7, available: 1, requested: 3 };
    /// assert_eq!(short.message(), "Only 1 left, and this needs 3.");
    /// assert!(short.to_string().contains("can_hold(3)"));
    /// ```
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::NotEnoughStock {
                available,
                requested,
                ..
            } if *available > 0 => format!("Only {available} left, and this needs {requested}."),
            Self::NotEnoughStock { .. } => "This is out of stock.".to_owned(),
            Self::NotForSale { .. } => "This isn't for sale.".to_owned(),
            Self::NotInOrganization { .. } => "This doesn't exist.".to_owned(),
            Self::HoldNotActive { .. } | Self::HoldExpired { .. } => {
                "This is no longer kept for you; add it again.".to_owned()
            }
            Self::HoldMoved { .. } => {
                "This moved to another cart or order, so it can't change here.".to_owned()
            }
            Self::BelowHeld { held, .. } => {
                format!("{held} of these are kept for customers, so there can't be fewer on hand.")
            }
            Self::KeyReused { .. } => "That was done already, with other details.".to_owned(),
            Self::HandleTaken { handle } => {
                format!("Another product has the handle {handle}: choose another.")
            }
            Self::SkuTaken { sku } => format!("Another variant has the SKU {sku}."),
            Self::TooManyVariants { most, .. } => {
                format!("A product can have at most {most} variants.")
            }
            Self::Invalid { reason, .. } => reason.clone(),
            Self::Config { .. } => "Inventory isn't set up right yet.".to_owned(),
            Self::Money(error) => error.to_string(),
        }
    }

    /// The body a JSON client gets: the plain [`message`](Self::message), the
    /// [`code`](Self::code) as `error`, and the refusal's fields but a `message` of its own,
    /// which the plain message says.
    pub(crate) fn body(&self) -> Value {
        let mut body = json!({ "message": self.message(), "error": self.code() });
        if let Ok(Value::Object(tagged)) = serde_json::to_value(self)
            && let Some((_, Value::Object(fields))) = tagged.into_iter().next()
        {
            for (field, value) in fields {
                if field != "message" {
                    body[field] = value;
                }
            }
        }
        body
    }

    /// The package's error inside a `laravel::Error`, as the async calls return it.
    ///
    /// ```
    /// use laravel_inventory::Error;
    ///
    /// let error: laravel::Error = Error::HoldExpired { hold_id: 9 }.into();
    ///
    /// assert!(matches!(Error::from_laravel(&error), Some(Error::HoldExpired { .. })));
    /// ```
    #[must_use]
    pub fn from_laravel(error: &laravel::Error) -> Option<&Self> {
        error.downcast_ref::<Self>()
    }
}

/// The checks of [`InventoryError`], one per variant, each with its doc comment and example.
macro_rules! checks {
    ($($method:ident => $variant:ident,)*) => {
        /// Checks on a `laravel::Error` for each refusal, so the common case needs no `match`:
        /// `error.is_not_enough_stock()`. It's in the prelude. [`Error::from_laravel`] gets the
        /// refusal back, to match on its fields.
        ///
        /// ```no_run
        /// use laravel_inventory::prelude::*;
        ///
        /// # async fn example(variant: Variant, cart: impl HoldsStock) -> laravel::Result<()> {
        /// match cart.hold(&variant, 1).await {
        ///     Err(error) if error.is_not_enough_stock() => { /* sold out */ }
        ///     result => { result?; }
        /// }
        /// # Ok(()) }
        /// ```
        pub trait InventoryError {
            $(
                #[doc = concat!("Whether this is [`Error::", stringify!($variant), "`].")]
                ///
                /// ```
                /// use laravel_inventory::prelude::*;
                ///
                #[doc = concat!("fn refused(error: &laravel::Error) -> bool {\n    error.", stringify!($method), "()\n}")]
                /// ```
                fn $method(&self) -> bool;
            )*
        }

        impl Error {
            /// The refusal's name for a client, as JSON's `error` gives it: its variant in snake
            /// case, as its check has it, such as `not_enough_stock` for
            /// [`is_not_enough_stock`](InventoryError::is_not_enough_stock).
            ///
            /// ```
            /// use laravel_inventory::Error;
            ///
            /// assert_eq!(Error::SkuTaken { sku: "TS-S-RED".into() }.code(), "sku_taken");
            /// ```
            #[must_use]
            pub fn code(&self) -> &'static str {
                match self {
                    $(Self::$variant { .. } => &stringify!($method)[3..],)*
                }
            }
        }

        impl InventoryError for laravel::Error {
            $(
                fn $method(&self) -> bool {
                    matches!(self.downcast_ref(), Some(Error::$variant { .. }))
                }
            )*
        }
    };
}

checks! {
    is_not_enough_stock => NotEnoughStock,
    is_not_for_sale => NotForSale,
    is_not_in_organization => NotInOrganization,
    is_hold_not_active => HoldNotActive,
    is_hold_expired => HoldExpired,
    is_hold_moved => HoldMoved,
    is_below_held => BelowHeld,
    is_key_reused => KeyReused,
    is_handle_taken => HandleTaken,
    is_sku_taken => SkuTaken,
    is_too_many_variants => TooManyVariants,
    is_invalid => Invalid,
    is_config => Config,
    is_money => Money,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_json_clients_a_code_a_plain_message_and_the_fields() {
        let short = Error::NotEnoughStock {
            variant_id: 7,
            available: 2,
            requested: 5,
        };
        assert_eq!(
            short.body(),
            json!({
                "message": "Only 2 left, and this needs 5.",
                "error": "not_enough_stock",
                "variant_id": 7,
                "available": 2,
                "requested": 5,
            })
        );
        let gone = Error::NotEnoughStock {
            variant_id: 7,
            available: 0,
            requested: 1,
        };
        assert_eq!(gone.message(), "This is out of stock.");

        let not_active = Error::HoldNotActive {
            hold_id: 3,
            status: HoldStatus::Committed,
        };
        assert_eq!(not_active.body()["status"], "committed");
        assert!(not_active.to_string().contains("Committed already"));

        assert_eq!(
            Error::invalid(
                "A quantity can't be over 1,000,000,000.",
                "cart.hold(&variant, quantity) is 1000000001: give 1,000,000,000 or fewer"
            )
            .body(),
            json!({ "message": "A quantity can't be over 1,000,000,000.", "error": "invalid" }),
            "the customer is told why, and the developer's message stays in the log"
        );

        assert_eq!(
            Error::NotInOrganization { product_id: 4 }.body(),
            json!({ "message": "This doesn't exist.", "error": "not_in_organization", "product_id": 4 })
        );
        assert_eq!(Error::HoldMoved { hold_id: 3 }.code(), "hold_moved");
        assert_eq!(
            Error::KeyReused { key: "PO-1".into() }.body()["key"],
            "PO-1"
        );

        let money = Error::Money(laravel_currency::Error::Overflow).body();
        assert_eq!(money["error"], "money");
        assert!(money["message"].as_str().unwrap().contains("too large"));
    }
}

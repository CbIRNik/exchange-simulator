use std::cmp::min;

use match_engine::{Amount, ClientOrderId, OrderSide, OrderType};
use rust_decimal::{Decimal, RoundingStrategy};
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::{
    contract::{Asset, Balance, ExchangeRejectReason, OrderRole},
    market::MarketSpec,
};

const FEE_ROUND_DP: u32 = 12;
const INTERNAL_SCALE: u32 = 18;
const FEE_ROUND_UNIT_18: i128 = 1_000_000; // 10^(18 - 12)
const MAX_DECIMAL_MANTISSA: u128 = (1_u128 << 96) - 1;

const POW10: [i128; 19] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
    10_000_000_000,
    100_000_000_000,
    1_000_000_000_000,
    10_000_000_000_000,
    100_000_000_000_000,
    1_000_000_000_000_000,
    10_000_000_000_000_000,
    100_000_000_000_000_000,
    1_000_000_000_000_000_000,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeeSchedule {
    pub maker_rate: Decimal,
    pub taker_rate: Decimal,
}

impl Default for FeeSchedule {
    fn default() -> Self {
        Self {
            maker_rate: Decimal::new(2, 4), // 0.0002 = 2 bps
            taker_rate: Decimal::new(5, 4), // 0.0005 = 5 bps
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReservationSnapshot {
    reservation: Reservation,
}

#[derive(Debug, Clone)]
struct Reservation {
    user_id: Uuid,
    asset: Asset,
    remaining_locked: i128,
    limit_price: Option<Decimal>,
}

#[derive(Debug, Clone, Copy, Default)]
struct InternalBalance {
    available: i128,
    locked: i128,
}

impl InternalBalance {
    #[inline]
    fn total(self) -> i128 {
        self.available + self.locked
    }

    #[inline]
    fn to_balance(self) -> Balance {
        Balance {
            available: i128_to_decimal(self.available),
            locked: i128_to_decimal(self.locked),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AccountValuation {
    pub equity: Decimal,
    pub deposited_value: Decimal,
    pub pnl: Decimal,
}

#[derive(Debug, Default)]
pub struct Accounts {
    balances: FxHashMap<(Uuid, Asset), InternalBalance>,
    deposited_totals: FxHashMap<(Uuid, Asset), i128>,
    fee_vault: FxHashMap<Asset, i128>,
    reservations: FxHashMap<ClientOrderId, Reservation>,
    user_fees: FxHashMap<Uuid, FeeSchedule>,
    default_fee: FeeSchedule,
}

impl Accounts {
    pub fn new(default_fee: FeeSchedule) -> Self {
        Self {
            default_fee,
            ..Self::default()
        }
    }

    pub fn set_user_fee(&mut self, user_id: Uuid, fee: FeeSchedule) {
        self.user_fees.insert(user_id, fee);
    }

    pub fn deposit(&mut self, user_id: Uuid, asset: impl Into<Asset>, amount: Decimal) {
        assert!(amount >= Decimal::ZERO, "deposit amount must be non-negative");
        let asset = asset.into();
        let amount_18 = decimal_to_i128(amount).expect("deposit amount fits fixed-point i128");
        let bal = self.balances.entry((user_id, asset.clone())).or_default();
        bal.available += amount_18;
        *self
            .deposited_totals
            .entry((user_id, asset))
            .or_default() += amount_18;
    }

    pub fn balance(&self, user_id: Uuid, asset: &Asset) -> Option<Balance> {
        self.balances
            .get(&(user_id, asset.clone()))
            .map(|b| b.to_balance())
    }

    pub fn users(&self) -> Vec<Uuid> {
        let mut users: Vec<Uuid> = self.balances.keys().map(|(u, _)| *u).collect();
        users.sort_unstable();
        users.dedup();
        users
    }

    pub fn user_balances(&self, user_id: Uuid) -> Vec<(Asset, Balance)> {
        let mut out: Vec<(Asset, Balance)> = self
            .balances
            .iter()
            .filter(|((uid, _), _)| *uid == user_id)
            .map(|((_, asset), bal)| (asset.clone(), bal.to_balance()))
            .collect();
        out.sort_by(|a, b| a.0.0.cmp(&b.0.0));
        out
    }

    pub fn all_balances(&self) -> impl Iterator<Item = (Uuid, &Asset, Balance)> {
        self.balances
            .iter()
            .map(|((uid, asset), bal)| (*uid, asset, bal.to_balance()))
    }

    pub fn deposited_total(&self, user_id: Uuid, asset: &Asset) -> Decimal {
        self.deposited_totals
            .get(&(user_id, asset.clone()))
            .copied()
            .map(i128_to_decimal)
            .unwrap_or(Decimal::ZERO)
    }

    pub fn account_valuation(
        &self,
        user_id: Uuid,
        mark_prices: &FxHashMap<Asset, Decimal>,
    ) -> AccountValuation {
        let equity: Decimal = self
            .balances
            .iter()
            .filter(|((uid, _), _)| *uid == user_id)
            .filter_map(|((_, asset), bal)| {
                mark_prices
                    .get(asset)
                    .map(|px| i128_to_decimal(bal.total()) * *px)
            })
            .sum();

        let deposited_value: Decimal = self
            .deposited_totals
            .iter()
            .filter(|((uid, _), _)| *uid == user_id)
            .filter_map(|((_, asset), dep)| {
                mark_prices.get(asset).map(|px| i128_to_decimal(*dep) * *px)
            })
            .sum();

        AccountValuation {
            equity: equity.normalize(),
            deposited_value: deposited_value.normalize(),
            pnl: (equity - deposited_value).normalize(),
        }
    }

    pub fn fee_vault(&self, asset: &Asset) -> Decimal {
        self.fee_vault
            .get(asset)
            .copied()
            .map(i128_to_decimal)
            .unwrap_or(Decimal::ZERO)
    }

    /// Total circulating balance across all users plus exchange `fee_vault` for an asset.
    pub fn total_supply(&self, asset: &Asset) -> Decimal {
        let users_sum: i128 = self
            .balances
            .iter()
            .filter(|((_, a), _)| a == asset)
            .map(|(_, b)| b.total())
            .sum();
        let fee_sum = self.fee_vault.get(asset).copied().unwrap_or(0);
        i128_to_decimal(users_sum + fee_sum)
    }

    pub fn total_locked(&self, asset: &Asset) -> Decimal {
        let sum: i128 = self
            .balances
            .iter()
            .filter(|((_, a), _)| a == asset)
            .map(|(_, b)| b.locked)
            .sum();
        i128_to_decimal(sum)
    }

    #[inline]
    pub fn fee_schedule(&self, user_id: Uuid) -> FeeSchedule {
        self.user_fees
            .get(&user_id)
            .copied()
            .unwrap_or(self.default_fee)
    }

    pub fn reserve_for_order(
        &mut self,
        user_id: Uuid,
        client_order_id: ClientOrderId,
        side: OrderSide,
        amount: Amount,
        order_type: &OrderType,
        spec: &MarketSpec,
        estimated_market_buy_cost: Decimal,
    ) -> Result<(), ExchangeRejectReason> {
        let base_18 = amount_to_i128(amount, spec.amount_scale)?;

        match (side, order_type) {
            (OrderSide::Sell, _) => {
                self.lock_balance(user_id, client_order_id, &spec.base_asset, base_18, None)
            }
            (OrderSide::Buy, OrderType::Limit { price, .. }) => {
                if price.0 <= Decimal::ZERO {
                    return Err(ExchangeRejectReason::Engine(
                        match_engine::RejectReason::InvalidPrice,
                    ));
                }
                let needed_18 = mul_price_amount_18(price.0, amount, spec.amount_scale)
                    .ok_or(ExchangeRejectReason::InsufficientBalance)?;
                self.lock_balance(
                    user_id,
                    client_order_id,
                    &spec.quote_asset,
                    needed_18,
                    Some(price.0),
                )
            }
            (OrderSide::Buy, OrderType::Market) => {
                let est_18 = decimal_to_i128(estimated_market_buy_cost)
                    .ok_or(ExchangeRejectReason::InsufficientBalance)?;
                let avail_18 = self
                    .balances
                    .get(&(user_id, spec.quote_asset.clone()))
                    .map(|b| b.available)
                    .unwrap_or(0);
                if avail_18 < est_18 {
                    return Err(ExchangeRejectReason::InsufficientBalance);
                }
                // Temporarily lock available quote for atomic synchronous market sweep;
                // unused remainder is always unlocked right after `engine.process`.
                self.lock_balance(user_id, client_order_id, &spec.quote_asset, avail_18, None)
            }
        }
    }

    fn lock_balance(
        &mut self,
        user_id: Uuid,
        client_order_id: ClientOrderId,
        asset: &Asset,
        needed_18: i128,
        limit_price: Option<Decimal>,
    ) -> Result<(), ExchangeRejectReason> {
        let bal = self.balances.entry((user_id, asset.clone())).or_default();
        if bal.available < needed_18 {
            return Err(ExchangeRejectReason::InsufficientBalance);
        }
        bal.available -= needed_18;
        bal.locked += needed_18;
        self.reservations.insert(
            client_order_id,
            Reservation {
                user_id,
                asset: asset.clone(),
                remaining_locked: needed_18,
                limit_price,
            },
        );
        Ok(())
    }

    /// Settles a matched trade. Returns `(buyer_fee, seller_fee)`.
    #[allow(clippy::too_many_arguments)]
    pub fn settle_trade(
        &mut self,
        buyer_id: Uuid,
        seller_id: Uuid,
        buyer_order_id: ClientOrderId,
        seller_order_id: ClientOrderId,
        buyer_role: OrderRole,
        seller_role: OrderRole,
        price: Decimal,
        amount: Amount,
        spec: &MarketSpec,
    ) -> (Decimal, Decimal) {
        let base_18 = amount_to_i128(amount, spec.amount_scale).expect("matched amount fits i128");
        let quote_18 =
            mul_price_amount_18(price, amount, spec.amount_scale).expect("quote qty fits i128");

        // 1. Debit buyer locked quote (plus price improvement refund if limit buy)
        let buyer_res = self
            .reservations
            .get_mut(&buyer_order_id)
            .expect("buyer reservation must exist");
        let debit_locked = match buyer_res.limit_price {
            Some(limit_p) => {
                mul_price_amount_18(limit_p, amount, spec.amount_scale).expect("limit quote fits")
            }
            None => quote_18,
        };
        let improvement = (debit_locked - quote_18).max(0);
        let actual_debit = min(buyer_res.remaining_locked, debit_locked);
        buyer_res.remaining_locked -= actual_debit;
        let remove_buyer_res = buyer_res.remaining_locked == 0;

        let buyer_quote = self
            .balances
            .entry((buyer_id, spec.quote_asset.clone()))
            .or_default();
        buyer_quote.locked -= actual_debit;
        buyer_quote.available += improvement;

        if remove_buyer_res {
            self.reservations.remove(&buyer_order_id);
        }

        // 2. Credit buyer base minus fee (fee in received asset = base)
        let buyer_rate = match buyer_role {
            OrderRole::Maker => self.fee_schedule(buyer_id).maker_rate,
            OrderRole::Taker => self.fee_schedule(buyer_id).taker_rate,
        };
        let buyer_fee_18 = compute_fee_18(base_18, buyer_rate);
        self.balances
            .entry((buyer_id, spec.base_asset.clone()))
            .or_default()
            .available += base_18 - buyer_fee_18;
        if buyer_fee_18 != 0 {
            *self.fee_vault.entry(spec.base_asset.clone()).or_default() += buyer_fee_18;
        }

        // 3. Debit seller locked base
        let seller_res = self
            .reservations
            .get_mut(&seller_order_id)
            .expect("seller reservation must exist");
        let seller_debit = min(seller_res.remaining_locked, base_18);
        seller_res.remaining_locked -= seller_debit;
        let remove_seller_res = seller_res.remaining_locked == 0;

        self.balances
            .entry((seller_id, spec.base_asset.clone()))
            .or_default()
            .locked -= seller_debit;
        if remove_seller_res {
            self.reservations.remove(&seller_order_id);
        }

        // 4. Credit seller quote minus fee (fee in received asset = quote)
        let seller_rate = match seller_role {
            OrderRole::Maker => self.fee_schedule(seller_id).maker_rate,
            OrderRole::Taker => self.fee_schedule(seller_id).taker_rate,
        };
        let seller_fee_18 = compute_fee_18(quote_18, seller_rate);
        self.balances
            .entry((seller_id, spec.quote_asset.clone()))
            .or_default()
            .available += quote_18 - seller_fee_18;
        if seller_fee_18 != 0 {
            *self.fee_vault.entry(spec.quote_asset.clone()).or_default() += seller_fee_18;
        }

        (i128_to_decimal(buyer_fee_18), i128_to_decimal(seller_fee_18))
    }

    pub fn release_reservation(&mut self, order_id: ClientOrderId) {
        let Some(res) = self.reservations.remove(&order_id) else {
            return;
        };
        if res.remaining_locked == 0 {
            return;
        }
        let bal = self
            .balances
            .entry((res.user_id, res.asset))
            .or_default();
        let unlock = min(bal.locked, res.remaining_locked);
        bal.locked -= unlock;
        bal.available += unlock;
    }

    /// Adjusts an active order reservation for an amend request and returns the previous
    /// reservation snapshot so it can be restored atomically if the engine rejects the amend.
    pub fn adjust_reservation_for_amend(
        &mut self,
        client_order_id: ClientOrderId,
        side: OrderSide,
        new_amount: Amount,
        new_price: Decimal,
        spec: &MarketSpec,
    ) -> Result<ReservationSnapshot, ExchangeRejectReason> {
        let base_18 = amount_to_i128(new_amount, spec.amount_scale)?;
        if new_price <= Decimal::ZERO {
            return Err(ExchangeRejectReason::Engine(
                match_engine::RejectReason::InvalidPrice,
            ));
        }

        let (needed_18, new_limit_price) = match side {
            OrderSide::Sell => (base_18, None),
            OrderSide::Buy => {
                let quote_18 = mul_price_amount_18(new_price, new_amount, spec.amount_scale)
                    .ok_or(ExchangeRejectReason::InsufficientBalance)?;
                (quote_18, Some(new_price))
            }
        };

        let old_res = self
            .reservations
            .get(&client_order_id)
            .cloned()
            .ok_or(ExchangeRejectReason::OrderNotFound)?;

        let bal = self
            .balances
            .entry((old_res.user_id, old_res.asset.clone()))
            .or_default();

        if needed_18 > old_res.remaining_locked {
            let extra = needed_18 - old_res.remaining_locked;
            if bal.available < extra {
                return Err(ExchangeRejectReason::InsufficientBalance);
            }
            bal.available -= extra;
            bal.locked += extra;
        } else if needed_18 < old_res.remaining_locked {
            let refund = min(bal.locked, old_res.remaining_locked - needed_18);
            bal.locked -= refund;
            bal.available += refund;
        }

        let res = self
            .reservations
            .get_mut(&client_order_id)
            .expect("reservation checked above");
        res.remaining_locked = needed_18;
        res.limit_price = new_limit_price;

        Ok(ReservationSnapshot {
            reservation: old_res,
        })
    }

    pub fn restore_reservation(
        &mut self,
        client_order_id: ClientOrderId,
        snapshot: ReservationSnapshot,
    ) {
        let old = snapshot.reservation;
        let current_locked = self
            .reservations
            .get(&client_order_id)
            .map(|r| r.remaining_locked)
            .unwrap_or(0);

        let bal = self
            .balances
            .entry((old.user_id, old.asset.clone()))
            .or_default();

        if old.remaining_locked > current_locked {
            let extra = old.remaining_locked - current_locked;
            bal.available -= extra;
            bal.locked += extra;
        } else if old.remaining_locked < current_locked {
            let refund = min(bal.locked, current_locked - old.remaining_locked);
            bal.locked -= refund;
            bal.available += refund;
        }

        self.reservations.insert(client_order_id, old);
    }
}

pub fn try_amount_to_decimal(
    amount: Amount,
    amount_scale: u32,
) -> Result<Decimal, ExchangeRejectReason> {
    if !amount.is_positive() || amount > Amount::MAX_ORDER {
        return Err(ExchangeRejectReason::Engine(
            match_engine::RejectReason::InvalidAmount,
        ));
    }
    let val = i128::try_from(amount.raw()).map_err(|_| {
        ExchangeRejectReason::Engine(match_engine::RejectReason::InvalidAmount)
    })?;
    Ok(Decimal::from_i128_with_scale(val, amount_scale).normalize())
}

#[inline]
fn amount_to_i128(amount: Amount, amount_scale: u32) -> Result<i128, ExchangeRejectReason> {
    if !amount.is_positive() || amount > Amount::MAX_ORDER {
        return Err(ExchangeRejectReason::Engine(
            match_engine::RejectReason::InvalidAmount,
        ));
    }
    let raw = i128::try_from(amount.raw())
        .map_err(|_| ExchangeRejectReason::Engine(match_engine::RejectReason::InvalidAmount))?;
    if amount_scale <= INTERNAL_SCALE {
        raw.checked_mul(POW10[(INTERNAL_SCALE - amount_scale) as usize])
            .ok_or(ExchangeRejectReason::Engine(
                match_engine::RejectReason::InvalidAmount,
            ))
    } else {
        decimal_to_i128(Decimal::from_i128_with_scale(raw, amount_scale)).ok_or(
            ExchangeRejectReason::Engine(match_engine::RejectReason::InvalidAmount),
        )
    }
}

#[inline]
fn decimal_to_i128(d: Decimal) -> Option<i128> {
    let scale = d.scale();
    if scale <= INTERNAL_SCALE
        && let Some(scaled) = d
            .mantissa()
            .checked_mul(POW10[(INTERNAL_SCALE - scale) as usize])
    {
        return Some(scaled);
    }
    let rounded = d.round_dp_with_strategy(INTERNAL_SCALE, RoundingStrategy::MidpointAwayFromZero);
    let r_scale = rounded.scale();
    if r_scale <= INTERNAL_SCALE {
        rounded
            .mantissa()
            .checked_mul(POW10[(INTERNAL_SCALE - r_scale) as usize])
    } else {
        None
    }
}

#[inline]
fn mul_price_amount_18(price: Decimal, amount: Amount, amount_scale: u32) -> Option<i128> {
    let total_scale = amount_scale + price.scale();
    if total_scale <= INTERNAL_SCALE {
        let raw = i128::try_from(amount.raw()).ok()?;
        if let Some(prod) = raw.checked_mul(price.mantissa())
            && let Some(scaled) = prod.checked_mul(POW10[(INTERNAL_SCALE - total_scale) as usize])
        {
            return Some(scaled);
        }
    }
    let qty_dec = try_amount_to_decimal(amount, amount_scale).ok()?;
    let prod = price.normalize().checked_mul(qty_dec)?;
    decimal_to_i128(prod)
}

#[inline]
fn compute_fee_18(received_18: i128, rate: Decimal) -> i128 {
    if rate <= Decimal::ZERO || received_18 <= 0 {
        return 0;
    }
    let rate_scale = rate.scale();
    if rate_scale <= FEE_ROUND_DP
        && let Some(num) = received_18.checked_mul(rate.mantissa())
    {
        let denom = POW10[rate_scale as usize] * FEE_ROUND_UNIT_18;
        let rounded_12 = (num + denom / 2) / denom;
        let fee_18 = rounded_12 * FEE_ROUND_UNIT_18;
        return fee_18.min(received_18).max(0);
    }
    let rec_dec = i128_to_decimal(received_18);
    let raw = (rec_dec * rate)
        .round_dp_with_strategy(FEE_ROUND_DP, RoundingStrategy::MidpointAwayFromZero);
    decimal_to_i128(raw.min(rec_dec).max(Decimal::ZERO)).unwrap_or(0)
}

#[inline]
fn i128_to_decimal(mut val: i128) -> Decimal {
    if val == 0 {
        return Decimal::ZERO;
    }
    let mut scale = INTERNAL_SCALE;
    while scale >= 6 && val % 1_000_000 == 0 {
        val /= 1_000_000;
        scale -= 6;
    }
    while scale > 0 && val % 10 == 0 {
        val /= 10;
        scale -= 1;
    }
    while scale > 0 && val.unsigned_abs() > MAX_DECIMAL_MANTISSA {
        val /= 10;
        scale -= 1;
    }
    Decimal::from_i128_with_scale(val, scale)
}

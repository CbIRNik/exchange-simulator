use std::cmp::min;

use match_engine::{Amount, ClientOrderId, FixedPoint, OrderSide, OrderType, Price, RejectReason};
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

#[derive(Debug, Clone, Copy)]
pub struct ReservationSnapshot {
    reservation: Reservation,
}

#[derive(Debug, Clone, Copy)]
struct Reservation {
    user_idx: usize,
    asset_idx: usize,
    remaining_locked: i128,
    limit_price_18: Option<i128>,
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
    user_indices: FxHashMap<Uuid, usize>,
    users: Vec<Uuid>,
    asset_indices: FxHashMap<Asset, usize>,
    assets: Vec<Asset>,
    /// `balances[user_idx][asset_idx]`
    balances: Vec<Vec<InternalBalance>>,
    /// `deposited_totals[user_idx][asset_idx]`
    deposited_totals: Vec<Vec<i128>>,
    /// `fee_vault[asset_idx]`
    fee_vault: Vec<i128>,
    user_fees: Vec<FeeSchedule>,
    reservations: FxHashMap<ClientOrderId, Reservation>,
    default_fee: FeeSchedule,
}

impl Accounts {
    pub fn new(default_fee: FeeSchedule) -> Self {
        Self {
            default_fee,
            ..Self::default()
        }
    }

    pub fn ensure_asset_idx(&mut self, asset: &Asset) -> usize {
        if let Some(&idx) = self.asset_indices.get(asset) {
            return idx;
        }
        let idx = self.assets.len();
        self.assets.push(asset.clone());
        self.asset_indices.insert(asset.clone(), idx);
        self.fee_vault.push(0);
        for row in &mut self.balances {
            row.push(InternalBalance::default());
        }
        for row in &mut self.deposited_totals {
            row.push(0);
        }
        idx
    }

    #[inline]
    pub fn ensure_user_idx(&mut self, user_id: Uuid) -> usize {
        if let Some(&idx) = self.user_indices.get(&user_id) {
            return idx;
        }
        let idx = self.users.len();
        self.users.push(user_id);
        self.user_indices.insert(user_id, idx);
        let asset_count = self.assets.len();
        self.balances
            .push(vec![InternalBalance::default(); asset_count]);
        self.deposited_totals.push(vec![0; asset_count]);
        self.user_fees.push(self.default_fee);
        idx
    }

    pub fn set_user_fee(&mut self, user_id: Uuid, fee: FeeSchedule) {
        let user_idx = self.ensure_user_idx(user_id);
        self.user_fees[user_idx] = fee;
    }

    pub fn deposit(&mut self, user_id: Uuid, asset: impl Into<Asset>, amount: Decimal) {
        assert!(
            amount >= Decimal::ZERO,
            "deposit amount must be non-negative"
        );
        let asset = asset.into();
        let amount_18 = decimal_to_i128(amount).expect("deposit amount fits fixed-point i128");
        let user_idx = self.ensure_user_idx(user_id);
        let asset_idx = self.ensure_asset_idx(&asset);
        self.balances[user_idx][asset_idx].available += amount_18;
        self.deposited_totals[user_idx][asset_idx] += amount_18;
    }

    #[inline]
    pub fn balance(&self, user_id: Uuid, asset: &Asset) -> Option<Balance> {
        let &user_idx = self.user_indices.get(&user_id)?;
        let &asset_idx = self.asset_indices.get(asset)?;
        Some(self.balances[user_idx][asset_idx].to_balance())
    }

    pub fn users(&self) -> Vec<Uuid> {
        let mut users = self.users.clone();
        users.sort_unstable();
        users
    }

    pub fn user_balances(&self, user_id: Uuid) -> Vec<(Asset, Balance)> {
        let Some(&user_idx) = self.user_indices.get(&user_id) else {
            return Vec::new();
        };
        let mut out: Vec<(Asset, Balance)> = self
            .assets
            .iter()
            .enumerate()
            .map(|(asset_idx, asset)| {
                (
                    asset.clone(),
                    self.balances[user_idx][asset_idx].to_balance(),
                )
            })
            .collect();
        out.sort_by(|a, b| a.0.0.cmp(&b.0.0));
        out
    }

    pub fn all_balances(&self) -> impl Iterator<Item = (Uuid, &Asset, Balance)> {
        self.users
            .iter()
            .enumerate()
            .flat_map(move |(u_idx, &uid)| {
                self.assets.iter().enumerate().map(move |(a_idx, asset)| {
                    (uid, asset, self.balances[u_idx][a_idx].to_balance())
                })
            })
    }

    pub fn deposited_total(&self, user_id: Uuid, asset: &Asset) -> Decimal {
        let Some(&user_idx) = self.user_indices.get(&user_id) else {
            return Decimal::ZERO;
        };
        let Some(&asset_idx) = self.asset_indices.get(asset) else {
            return Decimal::ZERO;
        };
        i128_to_decimal(self.deposited_totals[user_idx][asset_idx])
    }

    pub fn account_valuation(
        &self,
        user_id: Uuid,
        mark_prices: &FxHashMap<Asset, Decimal>,
    ) -> AccountValuation {
        let Some(&user_idx) = self.user_indices.get(&user_id) else {
            return AccountValuation::default();
        };
        let mut equity = Decimal::ZERO;
        let mut deposited_value = Decimal::ZERO;
        for (a_idx, asset) in self.assets.iter().enumerate() {
            if let Some(px) = mark_prices.get(asset) {
                equity += i128_to_decimal(self.balances[user_idx][a_idx].total()) * *px;
                deposited_value += i128_to_decimal(self.deposited_totals[user_idx][a_idx]) * *px;
            }
        }
        AccountValuation {
            equity: equity.normalize(),
            deposited_value: deposited_value.normalize(),
            pnl: (equity - deposited_value).normalize(),
        }
    }

    pub fn fee_vault(&self, asset: &Asset) -> Decimal {
        let Some(&asset_idx) = self.asset_indices.get(asset) else {
            return Decimal::ZERO;
        };
        i128_to_decimal(self.fee_vault[asset_idx])
    }

    /// Total circulating balance across all users plus exchange `fee_vault` for an asset.
    pub fn total_supply(&self, asset: &Asset) -> Decimal {
        let Some(&asset_idx) = self.asset_indices.get(asset) else {
            return Decimal::ZERO;
        };
        let users_sum: i128 = self.balances.iter().map(|row| row[asset_idx].total()).sum();
        i128_to_decimal(users_sum + self.fee_vault[asset_idx])
    }

    pub fn total_locked(&self, asset: &Asset) -> Decimal {
        let Some(&asset_idx) = self.asset_indices.get(asset) else {
            return Decimal::ZERO;
        };
        let sum: i128 = self.balances.iter().map(|row| row[asset_idx].locked).sum();
        i128_to_decimal(sum)
    }

    #[inline]
    pub fn fee_schedule(&self, user_id: Uuid) -> FeeSchedule {
        self.user_indices
            .get(&user_id)
            .map(|&idx| self.user_fees[idx])
            .unwrap_or(self.default_fee)
    }

    #[allow(clippy::too_many_arguments)]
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
        let base_idx = self.ensure_asset_idx(&spec.base_asset);
        let quote_idx = self.ensure_asset_idx(&spec.quote_asset);
        self.reserve_for_order_indexed(
            user_id,
            client_order_id,
            side,
            amount,
            order_type,
            spec.price_scale,
            spec.amount_scale,
            base_idx,
            quote_idx,
            estimated_market_buy_cost,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn reserve_for_order_indexed(
        &mut self,
        user_id: Uuid,
        client_order_id: ClientOrderId,
        side: OrderSide,
        amount: Amount,
        order_type: &OrderType,
        price_scale: u32,
        amount_scale: u32,
        base_idx: usize,
        quote_idx: usize,
        estimated_market_buy_cost: Decimal,
    ) -> Result<(), ExchangeRejectReason> {
        let base_18 = amount_to_i128(amount, amount_scale)?;
        let user_idx = self.ensure_user_idx(user_id);

        match (side, order_type) {
            (OrderSide::Sell, _) => self.lock_balance_indexed(
                user_idx,
                asset_idx_sell(base_idx),
                client_order_id,
                base_18,
                None,
            ),
            (OrderSide::Buy, OrderType::Limit { price, .. }) => {
                let limit_p_18 = price_to_i128(*price, price_scale)?;
                let needed_18 = mul_price_amount_18(*price, price_scale, amount, amount_scale)
                    .ok_or(ExchangeRejectReason::InsufficientBalance)?;
                self.lock_balance_indexed(
                    user_idx,
                    quote_idx,
                    client_order_id,
                    needed_18,
                    Some(limit_p_18),
                )
            }
            (OrderSide::Buy, OrderType::Market) => {
                let est_18 = decimal_to_i128(estimated_market_buy_cost)
                    .ok_or(ExchangeRejectReason::InsufficientBalance)?;
                let avail_18 = self.balances[user_idx][quote_idx].available;
                if avail_18 < est_18 {
                    return Err(ExchangeRejectReason::InsufficientBalance);
                }
                self.lock_balance_indexed(user_idx, quote_idx, client_order_id, avail_18, None)
            }
        }
    }

    #[inline]
    fn lock_balance_indexed(
        &mut self,
        user_idx: usize,
        asset_idx: usize,
        client_order_id: ClientOrderId,
        needed_18: i128,
        limit_price_18: Option<i128>,
    ) -> Result<(), ExchangeRejectReason> {
        let bal = &mut self.balances[user_idx][asset_idx];
        if bal.available < needed_18 {
            return Err(ExchangeRejectReason::InsufficientBalance);
        }
        bal.available -= needed_18;
        bal.locked += needed_18;
        self.reservations.insert(
            client_order_id,
            Reservation {
                user_idx,
                asset_idx,
                remaining_locked: needed_18,
                limit_price_18,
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
        price: Price,
        amount: Amount,
        spec: &MarketSpec,
    ) -> (Decimal, Decimal) {
        let base_idx = self.ensure_asset_idx(&spec.base_asset);
        let quote_idx = self.ensure_asset_idx(&spec.quote_asset);
        self.settle_trade_indexed(
            buyer_id,
            seller_id,
            buyer_order_id,
            seller_order_id,
            buyer_role,
            seller_role,
            price,
            amount,
            spec.price_scale,
            spec.amount_scale,
            base_idx,
            quote_idx,
        )
    }

    /// Settles a matched trade using pre-resolved asset indices (zero asset hash lookups).
    #[allow(clippy::too_many_arguments)]
    pub fn settle_trade_indexed(
        &mut self,
        buyer_id: Uuid,
        seller_id: Uuid,
        buyer_order_id: ClientOrderId,
        seller_order_id: ClientOrderId,
        buyer_role: OrderRole,
        seller_role: OrderRole,
        price: Price,
        amount: Amount,
        price_scale: u32,
        amount_scale: u32,
        base_idx: usize,
        quote_idx: usize,
    ) -> (Decimal, Decimal) {
        let base_18 = amount_to_i128(amount, amount_scale).expect("matched amount fits i128");
        let quote_18 = mul_price_amount_18(price, price_scale, amount, amount_scale)
            .expect("quote qty fits i128");

        // 1. Debit buyer locked quote (plus price improvement refund if limit buy)
        let buyer_res = self
            .reservations
            .get_mut(&buyer_order_id)
            .expect("buyer reservation must exist");
        let buyer_idx = buyer_res.user_idx;
        let debit_locked = match buyer_res.limit_price_18 {
            Some(limit_p_18) => mul_price18_amount_18(limit_p_18, amount, amount_scale)
                .expect("limit quote fits i128"),
            None => quote_18,
        };
        let improvement = (debit_locked - quote_18).max(0);
        let actual_debit = min(buyer_res.remaining_locked, debit_locked);
        buyer_res.remaining_locked -= actual_debit;
        let remove_buyer_res = buyer_res.remaining_locked == 0;

        let buyer_quote = &mut self.balances[buyer_idx][quote_idx];
        buyer_quote.locked -= actual_debit;
        buyer_quote.available += improvement;

        if remove_buyer_res {
            self.reservations.remove(&buyer_order_id);
        }

        // 2. Credit buyer base minus fee (fee in received asset = base)
        let buyer_sched = self.user_fees[buyer_idx];
        let buyer_rate = match buyer_role {
            OrderRole::Maker => buyer_sched.maker_rate,
            OrderRole::Taker => buyer_sched.taker_rate,
        };
        let buyer_fee_18 = compute_fee_18(base_18, buyer_rate);
        self.balances[buyer_idx][base_idx].available += base_18 - buyer_fee_18;
        if buyer_fee_18 != 0 {
            self.fee_vault[base_idx] += buyer_fee_18;
        }

        // 3. Debit seller locked base
        let seller_res = self
            .reservations
            .get_mut(&seller_order_id)
            .expect("seller reservation must exist");
        let seller_idx = seller_res.user_idx;
        let seller_debit = min(seller_res.remaining_locked, base_18);
        seller_res.remaining_locked -= seller_debit;
        let remove_seller_res = seller_res.remaining_locked == 0;

        self.balances[seller_idx][base_idx].locked -= seller_debit;
        if remove_seller_res {
            self.reservations.remove(&seller_order_id);
        }

        // 4. Credit seller quote minus fee (fee in received asset = quote)
        let _ = (buyer_id, seller_id);
        let seller_sched = self.user_fees[seller_idx];
        let seller_rate = match seller_role {
            OrderRole::Maker => seller_sched.maker_rate,
            OrderRole::Taker => seller_sched.taker_rate,
        };
        let seller_fee_18 = compute_fee_18(quote_18, seller_rate);
        self.balances[seller_idx][quote_idx].available += quote_18 - seller_fee_18;
        if seller_fee_18 != 0 {
            self.fee_vault[quote_idx] += seller_fee_18;
        }

        (
            i128_to_decimal(buyer_fee_18),
            i128_to_decimal(seller_fee_18),
        )
    }

    pub fn release_reservation(&mut self, order_id: ClientOrderId) {
        let Some(res) = self.reservations.remove(&order_id) else {
            return;
        };
        if res.remaining_locked == 0 {
            return;
        }
        let bal = &mut self.balances[res.user_idx][res.asset_idx];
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
        new_price: Price,
        spec: &MarketSpec,
    ) -> Result<ReservationSnapshot, ExchangeRejectReason> {
        let base_18 = amount_to_i128(new_amount, spec.amount_scale)?;
        let new_limit_p_18 = price_to_i128(new_price, spec.price_scale)?;

        let (needed_18, new_limit_price_18) = match side {
            OrderSide::Sell => (base_18, None),
            OrderSide::Buy => {
                let quote_18 =
                    mul_price_amount_18(new_price, spec.price_scale, new_amount, spec.amount_scale)
                        .ok_or(ExchangeRejectReason::InsufficientBalance)?;
                (quote_18, Some(new_limit_p_18))
            }
        };

        let old_res = *self
            .reservations
            .get(&client_order_id)
            .ok_or(ExchangeRejectReason::OrderNotFound)?;

        let bal = &mut self.balances[old_res.user_idx][old_res.asset_idx];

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
        res.limit_price_18 = new_limit_price_18;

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

        let bal = &mut self.balances[old.user_idx][old.asset_idx];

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

#[inline(always)]
fn asset_idx_sell(base_idx: usize) -> usize {
    base_idx
}

fn try_fixed_to_decimal<T: FixedPoint>(
    value: T,
    scale: u32,
    invalid_reason: RejectReason,
) -> Result<Decimal, ExchangeRejectReason>
where
    T::Raw: TryInto<i128>,
{
    if !value.is_valid_order() {
        return Err(ExchangeRejectReason::Engine(invalid_reason));
    }
    let val = value
        .into_raw()
        .try_into()
        .map_err(|_| ExchangeRejectReason::Engine(invalid_reason))?;
    Ok(Decimal::from_i128_with_scale(val, scale).normalize())
}

pub fn try_amount_to_decimal(
    amount: Amount,
    amount_scale: u32,
) -> Result<Decimal, ExchangeRejectReason> {
    try_fixed_to_decimal(amount, amount_scale, RejectReason::InvalidAmount)
}

pub fn try_price_to_decimal(
    price: Price,
    price_scale: u32,
) -> Result<Decimal, ExchangeRejectReason> {
    try_fixed_to_decimal(price, price_scale, RejectReason::InvalidPrice)
}

#[inline]
fn fixed_to_i128<T: FixedPoint>(
    value: T,
    scale: u32,
    invalid_reason: RejectReason,
) -> Result<i128, ExchangeRejectReason>
where
    T::Raw: TryInto<i128>,
{
    if !value.is_valid_order() {
        return Err(ExchangeRejectReason::Engine(invalid_reason));
    }
    let raw = value
        .into_raw()
        .try_into()
        .map_err(|_| ExchangeRejectReason::Engine(invalid_reason))?;
    if scale <= INTERNAL_SCALE {
        raw.checked_mul(POW10[(INTERNAL_SCALE - scale) as usize])
            .ok_or(ExchangeRejectReason::Engine(invalid_reason))
    } else {
        decimal_to_i128(Decimal::from_i128_with_scale(raw, scale))
            .ok_or(ExchangeRejectReason::Engine(invalid_reason))
    }
}

#[inline]
fn amount_to_i128(amount: Amount, amount_scale: u32) -> Result<i128, ExchangeRejectReason> {
    fixed_to_i128(amount, amount_scale, RejectReason::InvalidAmount)
}

#[inline]
fn price_to_i128(price: Price, price_scale: u32) -> Result<i128, ExchangeRejectReason> {
    fixed_to_i128(price, price_scale, RejectReason::InvalidPrice)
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
fn mul_price_amount_18(
    price: Price,
    price_scale: u32,
    amount: Amount,
    amount_scale: u32,
) -> Option<i128> {
    let total_scale = price_scale + amount_scale;
    if total_scale <= INTERNAL_SCALE
        && let (Ok(p), Ok(a)) = (i128::try_from(price.raw()), i128::try_from(amount.raw()))
        && let Some(prod) = p.checked_mul(a)
        && let Some(scaled) = prod.checked_mul(POW10[(INTERNAL_SCALE - total_scale) as usize])
    {
        return Some(scaled);
    }
    let price_dec = try_price_to_decimal(price, price_scale).ok()?;
    let qty_dec = try_amount_to_decimal(amount, amount_scale).ok()?;
    let prod = price_dec.checked_mul(qty_dec)?;
    decimal_to_i128(prod)
}

#[inline]
fn mul_price18_amount_18(price_18: i128, amount: Amount, amount_scale: u32) -> Option<i128> {
    if amount_scale <= INTERNAL_SCALE {
        let div = POW10[amount_scale as usize];
        if price_18 % div == 0 {
            let raw = i128::try_from(amount.raw()).ok()?;
            if let Some(res) = (price_18 / div).checked_mul(raw) {
                return Some(res);
            }
        }
    }
    let price_dec = i128_to_decimal(price_18);
    let qty_dec = try_amount_to_decimal(amount, amount_scale).ok()?;
    decimal_to_i128(price_dec.checked_mul(qty_dec)?)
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

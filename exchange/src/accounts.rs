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
    remaining_locked: Decimal,
    limit_price: Option<Decimal>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AccountValuation {
    pub equity: Decimal,
    pub deposited_value: Decimal,
    pub pnl: Decimal,
}

#[derive(Debug, Default)]
pub struct Accounts {
    balances: FxHashMap<(Uuid, Asset), Balance>,
    deposited_totals: FxHashMap<(Uuid, Asset), Decimal>,
    fee_vault: FxHashMap<Asset, Decimal>,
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
        let norm = amount.normalize();
        let bal = self.balances.entry((user_id, asset.clone())).or_default();
        bal.available += norm;
        *self
            .deposited_totals
            .entry((user_id, asset))
            .or_default() += norm;
    }

    pub fn balance(&self, user_id: Uuid, asset: &Asset) -> Option<Balance> {
        self.balances.get(&(user_id, asset.clone())).copied()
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
            .map(|((_, asset), bal)| (asset.clone(), *bal))
            .collect();
        out.sort_by(|a, b| a.0.0.cmp(&b.0.0));
        out
    }

    pub fn all_balances(&self) -> impl Iterator<Item = (Uuid, &Asset, Balance)> {
        self.balances
            .iter()
            .map(|((uid, asset), bal)| (*uid, asset, *bal))
    }

    pub fn deposited_total(&self, user_id: Uuid, asset: &Asset) -> Decimal {
        self.deposited_totals
            .get(&(user_id, asset.clone()))
            .copied()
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
                mark_prices.get(asset).map(|px| bal.total() * *px)
            })
            .sum();

        let deposited_value: Decimal = self
            .deposited_totals
            .iter()
            .filter(|((uid, _), _)| *uid == user_id)
            .filter_map(|((_, asset), dep)| {
                mark_prices.get(asset).map(|px| *dep * *px)
            })
            .sum();

        AccountValuation {
            equity: equity.normalize(),
            deposited_value: deposited_value.normalize(),
            pnl: (equity - deposited_value).normalize(),
        }
    }

    pub fn fee_vault(&self, asset: &Asset) -> Decimal {
        self.fee_vault.get(asset).copied().unwrap_or(Decimal::ZERO)
    }

    /// Total circulating balance across all users plus exchange `fee_vault` for an asset.
    pub fn total_supply(&self, asset: &Asset) -> Decimal {
        let users_sum: Decimal = self
            .balances
            .iter()
            .filter(|((_, a), _)| a == asset)
            .map(|(_, b)| b.total())
            .sum();
        users_sum + self.fee_vault(asset)
    }

    pub fn total_locked(&self, asset: &Asset) -> Decimal {
        self.balances
            .iter()
            .filter(|((_, a), _)| a == asset)
            .map(|(_, b)| b.locked)
            .sum()
    }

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
        let base_qty = try_amount_to_decimal(amount, spec.amount_scale)?;

        match (side, order_type) {
            (OrderSide::Sell, _) => {
                self.lock_balance(user_id, client_order_id, &spec.base_asset, base_qty, None)
            }
            (OrderSide::Buy, OrderType::Limit { price, .. }) => {
                let norm_price = price.0.normalize();
                if norm_price <= Decimal::ZERO {
                    return Err(ExchangeRejectReason::Engine(
                        match_engine::RejectReason::InvalidPrice,
                    ));
                }
                let needed = norm_price
                    .checked_mul(base_qty)
                    .ok_or(ExchangeRejectReason::InsufficientBalance)?
                    .normalize();
                self.lock_balance(
                    user_id,
                    client_order_id,
                    &spec.quote_asset,
                    needed,
                    Some(norm_price),
                )
            }
            (OrderSide::Buy, OrderType::Market) => {
                let avail = self
                    .balance(user_id, &spec.quote_asset)
                    .map(|b| b.available)
                    .unwrap_or(Decimal::ZERO);
                if avail < estimated_market_buy_cost {
                    return Err(ExchangeRejectReason::InsufficientBalance);
                }
                // Temporarily lock available quote for atomic synchronous market sweep;
                // unused remainder is always unlocked right after `engine.process`.
                self.lock_balance(user_id, client_order_id, &spec.quote_asset, avail, None)
            }
        }
    }

    fn lock_balance(
        &mut self,
        user_id: Uuid,
        client_order_id: ClientOrderId,
        asset: &Asset,
        needed: Decimal,
        limit_price: Option<Decimal>,
    ) -> Result<(), ExchangeRejectReason> {
        let bal = self.balances.entry((user_id, asset.clone())).or_default();
        if bal.available < needed {
            return Err(ExchangeRejectReason::InsufficientBalance);
        }
        bal.available -= needed;
        bal.locked += needed;
        self.reservations.insert(
            client_order_id,
            Reservation {
                user_id,
                asset: asset.clone(),
                remaining_locked: needed,
                limit_price,
            },
        );
        Ok(())
    }

    /// Settles a matched trade. Returns `(buyer_fee, seller_fee)`.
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
        let base_qty = try_amount_to_decimal(amount, spec.amount_scale)
            .expect("matched amount fits Decimal");
        let trade_price = price.normalize();
        let quote_qty = (trade_price * base_qty).normalize();

        // 1. Debit buyer locked quote (plus price improvement refund if limit buy)
        let buyer_res = self
            .reservations
            .get_mut(&buyer_order_id)
            .expect("buyer reservation must exist");
        let debit_locked = match buyer_res.limit_price {
            Some(limit_p) => (limit_p * base_qty).normalize(),
            None => quote_qty,
        };
        let improvement = (debit_locked - quote_qty).max(Decimal::ZERO);
        let actual_debit = min(buyer_res.remaining_locked, debit_locked);
        buyer_res.remaining_locked -= actual_debit;

        let buyer_quote = self
            .balances
            .entry((buyer_id, spec.quote_asset.clone()))
            .or_default();
        buyer_quote.locked -= actual_debit;
        buyer_quote.available += improvement;

        if buyer_res.remaining_locked.is_zero() {
            self.reservations.remove(&buyer_order_id);
        }

        // 2. Credit buyer base minus fee (fee in received asset = base)
        let buyer_rate = match buyer_role {
            OrderRole::Maker => self.fee_schedule(buyer_id).maker_rate,
            OrderRole::Taker => self.fee_schedule(buyer_id).taker_rate,
        };
        let buyer_fee = compute_fee(base_qty, buyer_rate);
        self.balances
            .entry((buyer_id, spec.base_asset.clone()))
            .or_default()
            .available += base_qty - buyer_fee;
        *self.fee_vault.entry(spec.base_asset.clone()).or_default() += buyer_fee;

        // 3. Debit seller locked base
        let seller_res = self
            .reservations
            .get_mut(&seller_order_id)
            .expect("seller reservation must exist");
        let seller_debit = min(seller_res.remaining_locked, base_qty);
        seller_res.remaining_locked -= seller_debit;
        self.balances
            .entry((seller_id, spec.base_asset.clone()))
            .or_default()
            .locked -= seller_debit;
        if seller_res.remaining_locked.is_zero() {
            self.reservations.remove(&seller_order_id);
        }

        // 4. Credit seller quote minus fee (fee in received asset = quote)
        let seller_rate = match seller_role {
            OrderRole::Maker => self.fee_schedule(seller_id).maker_rate,
            OrderRole::Taker => self.fee_schedule(seller_id).taker_rate,
        };
        let seller_fee = compute_fee(quote_qty, seller_rate);
        self.balances
            .entry((seller_id, spec.quote_asset.clone()))
            .or_default()
            .available += quote_qty - seller_fee;
        *self.fee_vault.entry(spec.quote_asset.clone()).or_default() += seller_fee;

        (buyer_fee, seller_fee)
    }

    pub fn release_reservation(&mut self, order_id: ClientOrderId) {
        let Some(res) = self.reservations.remove(&order_id) else {
            return;
        };
        if res.remaining_locked.is_zero() {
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
        let base_qty = try_amount_to_decimal(new_amount, spec.amount_scale)?;
        let norm_price = new_price.normalize();
        if norm_price <= Decimal::ZERO {
            return Err(ExchangeRejectReason::Engine(
                match_engine::RejectReason::InvalidPrice,
            ));
        }

        let (needed, new_limit_price) = match side {
            OrderSide::Sell => (base_qty, None),
            OrderSide::Buy => {
                let quote_needed = norm_price
                    .checked_mul(base_qty)
                    .ok_or(ExchangeRejectReason::InsufficientBalance)?
                    .normalize();
                (quote_needed, Some(norm_price))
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

        if needed > old_res.remaining_locked {
            let extra = needed - old_res.remaining_locked;
            if bal.available < extra {
                return Err(ExchangeRejectReason::InsufficientBalance);
            }
            bal.available -= extra;
            bal.locked += extra;
        } else if needed < old_res.remaining_locked {
            let refund = min(bal.locked, old_res.remaining_locked - needed);
            bal.locked -= refund;
            bal.available += refund;
        }

        let res = self
            .reservations
            .get_mut(&client_order_id)
            .expect("reservation checked above");
        res.remaining_locked = needed;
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
            .unwrap_or(Decimal::ZERO);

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

fn compute_fee(received: Decimal, rate: Decimal) -> Decimal {
    if rate <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let raw = (received * rate).round_dp_with_strategy(FEE_ROUND_DP, RoundingStrategy::MidpointAwayFromZero);
    raw.min(received).max(Decimal::ZERO).normalize()
}

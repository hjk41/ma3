SET LOCAL search_path = ma3v2, public;

-- Subscription checkouts are stored as payment_orders while they are still
-- open, so a double click can reuse the same Paddle transaction (architecture
-- §9.5). The other kinds remain the one-time prepaid term and seat top-up.
ALTER TABLE payment_orders DROP CONSTRAINT payment_orders_kind_check;
ALTER TABLE payment_orders ADD CONSTRAINT payment_orders_kind_check
  CHECK (kind IN ('subscription','prepaid_term','seat_topup'));

CREATE INDEX ON payment_orders (org_id, kind, status, created_at DESC);

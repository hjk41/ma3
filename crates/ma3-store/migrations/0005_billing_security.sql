SET LOCAL search_path = ma3v2, public;

-- Server-created orders are the only trusted link between an org and a Paddle
-- subscription. These columns are filled when the transaction webhook arrives.
ALTER TABLE payment_orders ADD COLUMN provider_subscription_id text;
ALTER TABLE payment_orders ADD COLUMN provider_customer_id text;
CREATE INDEX ON payment_orders (provider_subscription_id)
  WHERE provider_subscription_id IS NOT NULL;

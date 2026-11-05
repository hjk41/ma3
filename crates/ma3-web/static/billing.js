(function () {
  // Paddle.js v2: the sandbox must be selected before Initialize().
  function init(box) {
    if (!window.Paddle) return false;
    if (box.dataset.environment === "sandbox") {
      window.Paddle.Environment.set("sandbox");
    }
    window.Paddle.Initialize({ token: box.dataset.clientToken });
    return true;
  }

  // Default payment link (/pay?_ptxn=txn_…): Paddle.js opens the checkout for
  // the transaction in the URL by itself once initialized.
  var pay = document.getElementById("paddle-pay");
  if (pay) {
    init(pay);
    return;
  }

  var box = document.getElementById("paddle-checkout");
  if (!box) return;

  // The success page refreshes for at most two minutes while the webhook lands.
  var meta = document.querySelector('meta[http-equiv="refresh"]');
  if (meta) {
    window.setTimeout(function () {
      if (meta.parentNode) meta.parentNode.removeChild(meta);
    }, 120000);
  }

  if (!init(box)) return;
  var options = { transactionId: box.dataset.transactionId };
  if (box.dataset.successUrl) {
    options.settings = {
      successUrl: new URL(box.dataset.successUrl, window.location.origin).href
    };
  }
  window.Paddle.Checkout.open(options);
})();

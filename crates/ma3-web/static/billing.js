(function () {
  var box = document.getElementById("paddle-checkout");
  if (!box) return;

  // The success page refreshes for at most two minutes while the webhook lands.
  var meta = document.querySelector('meta[http-equiv="refresh"]');
  if (meta) {
    window.setTimeout(function () {
      if (meta.parentNode) meta.parentNode.removeChild(meta);
    }, 120000);
  }

  if (!window.Paddle) return;
  window.Paddle.Initialize({
    token: box.dataset.clientToken,
    environment: box.dataset.environment
  });
  window.Paddle.Checkout.open({ transactionId: box.dataset.transactionId });
})();

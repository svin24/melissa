// Melissa's service worker: shows Web Push notifications (Settings → Account, Notifications on
// this device) and opens the page a click asks for. Served at /sw.js from this origin; it
// caches nothing and handles no fetches, so pages always come from Melissa herself.
"use strict";

self.addEventListener("install", function () {
  self.skipWaiting();
});

self.addEventListener("activate", function (event) {
  event.waitUntil(self.clients.claim());
});

// Only a path of this origin ("/attention"); anything else opens the home page.
function samePath(url) {
  if (typeof url !== "string" || url.charAt(0) !== "/" || url.charAt(1) === "/" || url.indexOf("\\") !== -1) {
    return "/";
  }
  return url;
}

self.addEventListener("push", function (event) {
  var data = {};
  try {
    data = event.data ? event.data.json() : {};
  } catch (e) {
    data = {};
  }
  var title = typeof data.title === "string" && data.title ? data.title : "Melissa";
  var options = {
    body: typeof data.body === "string" ? data.body : "",
    icon: "/assets/mark.svg",
    badge: "/assets/mark.svg",
    data: { url: samePath(data.url) },
  };
  if (typeof data.tag === "string" && data.tag) {
    options.tag = data.tag;
  }
  event.waitUntil(self.registration.showNotification(title, options));
});

self.addEventListener("notificationclick", function (event) {
  event.notification.close();
  var path = samePath(event.notification.data && event.notification.data.url);
  var target = new URL(path, self.location.origin).href;
  event.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then(function (list) {
      for (var i = 0; i < list.length; i++) {
        var c = list[i];
        if (new URL(c.url).origin === self.location.origin && "focus" in c) {
          return c.focus().then(function (w) {
            return w && "navigate" in w ? w.navigate(target) : w;
          });
        }
      }
      return self.clients.openWindow(target);
    })
  );
});

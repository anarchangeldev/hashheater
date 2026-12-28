<script lang="ts">
  // Animated flame; `intensity` 0–1 scales size and speed.
  let { intensity = 0.5 }: { intensity?: number } = $props()
  const i = $derived(Math.max(0.08, Math.min(1, intensity)))
</script>

<div class="flame" style="--i: {i}">
  <div class="tongue outer"></div>
  <div class="tongue mid"></div>
  <div class="tongue core"></div>
  <div class="glow"></div>
</div>

<style>
  .flame {
    position: relative;
    width: 120px;
    height: 160px;
    transform: scale(calc(0.55 + var(--i) * 0.45));
    transform-origin: bottom center;
    transition: transform 1.5s ease;
  }
  .tongue {
    position: absolute;
    left: 50%;
    bottom: 0;
    border-radius: 50% 50% 45% 45% / 60% 60% 40% 40%;
    transform-origin: bottom center;
    animation: flicker calc(1.6s - var(--i) * 0.8s) ease-in-out infinite alternate;
    filter: blur(1px);
  }
  .outer { width: 100px; height: 150px; margin-left: -50px; background: radial-gradient(ellipse at bottom, #ff5a1f, #c2300a 60%, transparent 75%); }
  .mid { width: 70px; height: 110px; margin-left: -35px; background: radial-gradient(ellipse at bottom, #ffb347, #ff7a2f 65%, transparent 80%); animation-delay: -0.3s; }
  .core { width: 36px; height: 60px; margin-left: -18px; background: radial-gradient(ellipse at bottom, #fff6d5, #ffd36b 70%, transparent 85%); animation-delay: -0.6s; }
  .glow {
    position: absolute;
    left: 50%;
    bottom: -20px;
    width: 220px;
    height: 80px;
    margin-left: -110px;
    background: radial-gradient(ellipse, rgba(255, 122, 47, calc(0.15 + var(--i) * 0.35)), transparent 70%);
  }
  @keyframes flicker {
    0% { transform: scaleY(1) scaleX(1) rotate(-1.5deg); }
    50% { transform: scaleY(1.06) scaleX(0.96) rotate(1deg); }
    100% { transform: scaleY(0.97) scaleX(1.03) rotate(2deg); }
  }
  @media (prefers-reduced-motion: reduce) {
    .tongue { animation: none; }
  }
</style>

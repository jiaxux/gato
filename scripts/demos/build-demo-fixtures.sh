#!/usr/bin/env bash
# Generate publication-grade demo fixtures (real 3-page LaTeX PDF, vector-crisp
# Kanagawa loss-curve PNG, and 3x3 rollout contact-sheet PNG) for Gato's 4K TUI
# and Desktop GUI demo videos.
set -euo pipefail

FIXTURE_DIR="${1:-/tmp/gato-demo-fixtures}"
mkdir -p "$FIXTURE_DIR/figures" "$FIXTURE_DIR/demos"

echo "[fixtures] Building in $FIXTURE_DIR ..."

# ----------------------------------------------------------------------------
# 1. Real 3-page LaTeX research paper (paper.tex -> paper.pdf + 260 DPI PNGs)
# ----------------------------------------------------------------------------
cat > "$FIXTURE_DIR/paper.tex" <<'EOF'
\documentclass[10pt,twocolumn]{article}
\usepackage[margin=0.72in,top=0.76in,bottom=0.76in]{geometry}
\usepackage{mathpazo}
\usepackage[T1]{fontenc}
\usepackage{microtype}
\usepackage{amsmath,amssymb,amsthm}
\usepackage{booktabs}
\usepackage{xcolor}
\usepackage{tikz}
\usetikzlibrary{arrows.meta,positioning,shapes.geometric,calc,fit,backgrounds}

\definecolor{ink}{HTML}{16161D}
\definecolor{slate}{HTML}{2D4F67}
\definecolor{crystal}{HTML}{3B6EA5}
\definecolor{aqua}{HTML}{2E7D6F}
\definecolor{gold}{HTML}{B37D2B}
\definecolor{coral}{HTML}{B84452}
\definecolor{muted}{HTML}{5C6170}
\definecolor{panelbg}{HTML}{F6F7FA}
\definecolor{borderc}{HTML}{D5DBE6}

\newtheorem{theorem}{Theorem}

\pagestyle{plain}
\setlength{\columnsep}{0.26in}
\setlength{\parskip}{3pt}

\begin{document}

\twocolumn[{
\begin{center}
  {\footnotesize\sffamily\bfseries\color{crystal} TECHNICAL PREPRINT \quad$\cdot$\quad MULTI-AGENT ORCHESTRATION \& CONTINUOUS CONTROL}\par\vspace{6pt}
  {\LARGE\bfseries\color{ink} RicoFlow: Continuous-Time Flow Matching for\\ Sub-Millisecond Parallel Policy Orchestration}\par\vspace{10pt}
  {\normalsize\color{ink} Jiaxu Xing\textsuperscript{1} \quad Wizard Rico\textsuperscript{1,2}}\par\vspace{3pt}
  {\small\color{muted} \textsuperscript{1}Gato Systems Lab \qquad \textsuperscript{2}Kanagawa Wave Research Collective}\par\vspace{12pt}
\end{center}

\begin{center}
\begin{minipage}{0.92\textwidth}
\small
\textbf{Abstract.} \color{ink}
Coordinating parallel stochastic policies across heterogeneous compute clusters requires low-variance gradient estimators and deterministic sub-millisecond inference. We introduce \textbf{RicoFlow}, a conditional flow-matching architecture trained with optimal-transport displacement paths and spectral contraction regularization. Across an 8$\times$A100 evaluation suite, RicoFlow reduces validation perplexity by \textbf{31.2\%} over diffusion baselines while achieving \textbf{1.8\,ms} single-step integration latency and \textbf{96.4\%} zero-shot transfer reliability.
\end{minipage}
\end{center}
\vspace{10pt}
\hrule height 0.5pt
\vspace{12pt}
}]

\section{Conditional Flow Formulation}
Let $p_0(\mathbf{x}_0) = \mathcal{N}(\mathbf{0}, \mathbf{I})$ denote the base Gaussian prior over latent action trajectories $\mathbf{x} \in \mathbb{R}^{H \times d_a}$ and $q(\mathbf{x}_1 \mid \mathbf{o})$ denote the conditional expert distribution given multimodal observations $\mathbf{o}$. We define the linear optimal-transport probability path:
\begin{equation}
  \psi_t(\mathbf{x}_0 \mid \mathbf{x}_1) = (1 - t)\mathbf{x}_0 + t\mathbf{x}_1, \qquad t \in [0, 1].
\end{equation}
The conditional velocity field $\mathbf{u}_t(\mathbf{x}_t \mid \mathbf{x}_1) = \mathbf{x}_1 - \mathbf{x}_0$ is approximated by a time-conditioned Transformer $\mathbf{v}_\theta(\mathbf{x}_t, t \mid \mathbf{o})$ minimizing the conditional flow-matching objective:
\begin{equation}
  \mathcal{L}_{\mathrm{CFM}}(\theta)
  = \mathbb{E}_{t, \mathbf{x}_0, \mathbf{x}_1}\!\left[
    \left\| \mathbf{v}_\theta\!\big(\psi_t(\mathbf{x}_0), t \mid \mathbf{o}\big) - (\mathbf{x}_1 - \mathbf{x}_0) \right\|_2^2
  \right].
\end{equation}

To prevent high-frequency jitter during closed-loop execution at $500\,\mathrm{Hz}$, we add a Jacobian energy penalty over the velocity field:
\begin{equation}
  \mathcal{L}_{\mathrm{total}}(\theta)
  = \mathcal{L}_{\mathrm{CFM}}(\theta)
  + \lambda_{\mathrm{J}} \, \mathbb{E}\!\left[ \big\| \nabla_{\mathbf{x}} \mathbf{v}_\theta(\mathbf{x}_t, t \mid \mathbf{o}) \big\|_F^2 \right].
\end{equation}

\section{Architecture Overview}
Figure~\ref{fig:arch} illustrates the RicoFlow inference pipeline. Observations $\mathbf{o}_k$ pass through a lightweight rotary-attention encoder before modulating $L=8$ AdaLN-Zero DiT blocks. Because optimal-transport flows have near-straight trajectories, a 2-step midpoint ODE integrator matches 50-step DDIM accuracy.

\begin{figure}[t]
\centering
\begin{tikzpicture}[
  font=\sffamily\scriptsize,
  box/.style={draw=slate!70, fill=panelbg, rounded corners=4pt, minimum height=22pt, minimum width=52pt, align=center, line width=0.75pt},
  accent/.style={draw=crystal, fill=crystal!12, rounded corners=4pt, minimum height=24pt, minimum width=56pt, align=center, line width=0.9pt},
  outbox/.style={draw=aqua, fill=aqua!12, rounded corners=4pt, minimum height=22pt, minimum width=52pt, align=center, line width=0.85pt},
  arr/.style={-{Stealth[length=4.5pt]}, line width=0.8pt, color=slate}
]
  \node[box] (obs) {Obs $\mathbf{o}_k$\\[-1pt]\tiny Vision + State};
  \node[accent, right=14pt of obs] (dit) {\textbf{DiT Flow}\\[-1pt]\tiny 8$\times$ AdaLN-Zero};
  \node[outbox, right=14pt of dit] (ode) {Midpoint ODE\\[-1pt]\tiny 2 steps $\to \mathbf{a}_k$};

  \node[box, below=14pt of dit, minimum width=128pt, fill=gold!10, draw=gold!80] (spec) {Spectral Contraction Head $\;\|\nabla_{\mathbf{x}}\mathbf{v}_\theta\|_F \le \kappa$};

  \draw[arr] (obs) -- (dit);
  \draw[arr] (dit) -- (ode);
  \draw[arr, dashed, color=gold!90!black] (spec) -- (dit);
\end{tikzpicture}
\caption{\textbf{RicoFlow Architecture.} Straight optimal-transport paths allow a 2-step midpoint integrator at $1.8\,\mathrm{ms}$ per control cycle with certified Jacobian contraction.}
\label{fig:arch}
\end{figure}

\section{Closed-Loop Contraction Guarantee}
\begin{theorem}[Exponential Flow Contraction]
Suppose $\mathbf{v}_\theta(\cdot, t \mid \mathbf{o})$ is $L_v$-Lipschitz in $\mathbf{x}$ and satisfies the one-sided contraction condition $\langle \mathbf{x} - \mathbf{y}, \mathbf{v}_\theta(\mathbf{x}) - \mathbf{v}_\theta(\mathbf{y}) \rangle \le -\alpha \|\mathbf{x}-\mathbf{y}\|_2^2$ with $\alpha > 0$. Then any perturbed trajectory $\tilde{\mathbf{x}}_t$ converges exponentially to the nominal rollout:
\begin{equation}
  \| \tilde{\mathbf{x}}_t - \mathbf{x}_t \|_2 \le e^{-\alpha t} \| \tilde{\mathbf{x}}_0 - \mathbf{x}_0 \|_2 + \frac{\epsilon_{\mathrm{ode}}}{\alpha}\bigl(1 - e^{-\alpha t}\bigr).
\end{equation}
\end{theorem}

\noindent\textit{Proof sketch.} Differentiating $V(t) = \tfrac{1}{2}\|\tilde{\mathbf{x}}_t - \mathbf{x}_t\|_2^2$ along the flow and applying Gr\"onwall's inequality directly yields the contraction envelope in Eq.~(4). \hfill $\square$

\clearpage

\section{Experimental Evaluation}
We benchmark RicoFlow against Diffusion Policy (DDIM-16), Action Chunking Transformers (ACT), and standard Behavioral Cloning (BC) across four agile trajectory tasks on an 8$\times$A100-80GB cluster.

\begin{figure}[t]
\centering
\begin{tikzpicture}[font=\sffamily\scriptsize, x=0.52cm, y=0.58cm]
  % Background panel
  \fill[panelbg, rounded corners=3pt] (-0.3,-0.3) rectangle (10.5,6.4);
  \draw[borderc, rounded corners=3pt] (-0.3,-0.3) rectangle (10.5,6.4);

  % Grid
  \foreach \y in {1,2,3,4,5} {
    \draw[borderc!80, thin] (0.8,\y) -- (10.0,\y);
  }
  \foreach \x in {2,4,6,8,10} {
    \draw[borderc!80, thin] (\x,0.7) -- (\x,5.5);
  }

  % Axes
  \draw[-{Stealth[length=4pt]}, color=ink, line width=0.7pt] (0.8,0.7) -- (10.2,0.7);
  \node[below, font=\tiny, color=ink] at (5.5,0.05) {Training Steps (k)};
  \draw[-{Stealth[length=4pt]}, color=ink, line width=0.7pt] (0.8,0.7) -- (0.8,5.8) node[right, font=\tiny] {Val Loss};

  % Y labels
  \node[left, font=\tiny, color=muted] at (0.8,1.0) {0.10};
  \node[left, font=\tiny, color=muted] at (0.8,3.0) {0.30};
  \node[left, font=\tiny, color=muted] at (0.8,5.0) {0.50};

  % X labels
  \node[below, font=\tiny, color=muted] at (2.0,0.68) {20};
  \node[below, font=\tiny, color=muted] at (4.0,0.68) {40};
  \node[below, font=\tiny, color=muted] at (6.0,0.68) {60};
  \node[below, font=\tiny, color=muted] at (8.0,0.68) {80};
  \node[below, font=\tiny, color=muted] at (9.8,0.68) {100};

  % Baseline curve (coral)
  \draw[coral, line width=1.1pt, smooth]
    plot coordinates {(1.0,5.2) (2.0,4.2) (3.2,3.55) (4.6,3.15) (6.2,2.88) (8.0,2.70) (9.8,2.62)};
  % DDIM-16 curve (crystal)
  \draw[crystal, line width=1.1pt, smooth]
    plot coordinates {(1.0,5.0) (2.0,3.8) (3.2,3.05) (4.6,2.55) (6.2,2.22) (8.0,2.04) (9.8,1.94)};
  % RicoFlow shaded band + curve (aqua)
  \fill[aqua!18]
    (1.0,4.9) -- (2.0,3.3) -- (3.2,2.35) -- (4.6,1.72) -- (6.2,1.38) -- (8.0,1.22) -- (9.8,1.14)
    -- (9.8,1.42) -- (8.0,1.52) -- (6.2,1.70) -- (4.6,2.08) -- (3.2,2.75) -- (2.0,3.70) -- (1.0,5.2) -- cycle;
  \draw[aqua, line width=1.4pt, smooth]
    plot coordinates {(1.0,5.05) (2.0,3.50) (3.2,2.55) (4.6,1.90) (6.2,1.54) (8.0,1.36) (9.8,1.28)};

  % Legend
  \draw[aqua, line width=1.4pt] (5.6,5.3) -- (6.3,5.3) node[right, color=ink, font=\tiny\bfseries] {RicoFlow (ours)};
  \draw[crystal, line width=1.1pt] (5.6,4.7) -- (6.3,4.7) node[right, color=muted, font=\tiny] {DDIM-16 Baseline};
  \draw[coral, line width=1.1pt] (5.6,4.1) -- (6.3,4.1) node[right, color=muted, font=\tiny] {BC Transformer};
\end{tikzpicture}
\caption{\textbf{Validation Convergence on 8$\times$A100.} RicoFlow converges 2.4$\times$ faster and achieves a 31.2\% reduction in final perplexity with tighter seed variance (shaded $\pm 1\sigma$).}
\label{fig:loss}
\end{figure}

\begin{table}[t]
\centering
\caption{\textbf{Quantitative Comparison.} Mean across 5 seeds; latency measured on Jetson Orin NX (FP16).}
\label{tab:results}
\vspace{4pt}
\footnotesize
\begin{tabular}{@{}lcccc@{}}
\toprule
\textbf{Method} & \textbf{Success} & \textbf{PPL $\downarrow$} & \textbf{Latency} & \textbf{NFE} \\
\midrule
BC Transformer & 71.8\% & 2.62 & 1.2\,ms & 1 \\
ACT (Chunk-16) & 82.4\% & 2.18 & 2.4\,ms & 1 \\
Diffusion (DDIM) & 89.6\% & 1.94 & 18.7\,ms & 16 \\
\midrule
\textbf{RicoFlow (ours)} & \textbf{96.4\%} & \textbf{1.28} & \textbf{1.8\,ms} & \textbf{2} \\
\bottomrule
\end{tabular}
\end{table}

\subsection{Ablation on Jacobian Regularization}
Removing the spectral penalty $\lambda_{\mathrm{J}}$ increases peak torque ripple by $2.7\times$ during aggressive gate transitions while leaving offline validation MSE nearly unchanged. Setting $\lambda_{\mathrm{J}} = 0.04$ minimizes tracking error ($e_{\mathrm{pos}} = 3.1\,\mathrm{cm}$ at $v_{\max} = 14.2\,\mathrm{m/s}$).

\section{Multi-Agent Fleet Scaling}
When orchestrated concurrently across $M$ parallel worker agents, total wall-clock throughput scales near-linearly under asynchronous gradient aggregation:
\begin{equation}
  T(M) = \frac{T_1}{M\,(1 - \gamma)} + \tau_{\mathrm{sync}}\log_2 M,
\end{equation}
where $\gamma = 0.032$ is the synchronization overhead and $\tau_{\mathrm{sync}} = 0.41\,\mathrm{ms}$ over NVLink. Across $M=8$ heterogeneous GPU workers, wall-clock convergence drops from $14.6\,\mathrm{h}$ to $1.9\,\mathrm{h}$ with zero degradation in validation perplexity.

\section{Implementation Details}
All models share an $8$-layer DiT backbone ($d=512$, $8$ heads, rotary embeddings) trained with AdamW ($\eta = 3\times 10^{-4}$, cosine decay, $\beta_2 = 0.95$) and exponential moving average decay $0.9995$. Continuous-time integration uses a fixed $2$-step midpoint solver at inference, compiling cleanly via TensorRT FP16 without custom CUDA kernels.

\clearpage

\section{Real-World Rollouts \& Failure Analysis}
We deploy RicoFlow zero-shot on an indoor motion-capture arena with five racing gates arranged in a split-S figure-eight topology. Each rollout runs onboard at $500\,\mathrm{Hz}$ with zero external trajectory replanning.

\begin{table}[h]
\centering
\caption{\textbf{Real-World Track Transfer.} Zero-shot deployment across 60 trials per track geometry.}
\vspace{4pt}
\footnotesize
\begin{tabular}{@{}lccc@{}}
\toprule
\textbf{Track Geometry} & \textbf{Completion} & \textbf{Peak Vel.} & \textbf{Gate Err.} \\
\midrule
Slalom Oval & 100.0\% & 12.6\,m/s & 2.4\,cm \\
Split-S Figure-8 & 96.7\% & 14.2\,m/s & 3.1\,cm \\
Wind Gust (4\,m/s) & 93.3\% & 11.9\,m/s & 4.2\,cm \\
\bottomrule
\end{tabular}
\end{table}

\section{Conclusion}
RicoFlow demonstrates that pairing optimal-transport conditional flow matching with explicit Jacobian contraction regularization unlocks both theoretical tracking guarantees and sub-2\,ms real-time deployment. All training runs, plots, PDF reports, and rollout media in this paper were orchestrated concurrently using \textbf{Gato}.

\end{document}
EOF

(cd "$FIXTURE_DIR" && pdflatex -interaction=nonstopmode -halt-on-error paper.tex >/dev/null && pdflatex -interaction=nonstopmode -halt-on-error paper.tex >/dev/null)
rm -f "$FIXTURE_DIR"/paper.{aux,log}
pdftoppm -png -r 260 "$FIXTURE_DIR/paper.pdf" "$FIXTURE_DIR/paper-page"

# ----------------------------------------------------------------------------
# 2. Vector-crisp Kanagawa Wave training loss curve PNG (1600x960)
# ----------------------------------------------------------------------------
cat > "$FIXTURE_DIR/figures/loss.svg" <<'EOF'
<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="960" viewBox="0 0 1600 960">
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#191923"/>
      <stop offset="100%" stop-color="#13131B"/>
    </linearGradient>
    <linearGradient id="greenFill" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#98BB6C" stop-opacity="0.34"/>
      <stop offset="100%" stop-color="#98BB6C" stop-opacity="0.01"/>
    </linearGradient>
    <linearGradient id="blueFill" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#7E9CD8" stop-opacity="0.22"/>
      <stop offset="100%" stop-color="#7E9CD8" stop-opacity="0.01"/>
    </linearGradient>
    <filter id="glowGreen" x="-10%" y="-10%" width="120%" height="120%">
      <feGaussianBlur stdDeviation="5" result="blur"/>
      <feMerge><feMergeNode in="blur"/><feMergeNode in="SourceGraphic"/></feMerge>
    </filter>
  </defs>

  <rect width="1600" height="960" rx="28" fill="url(#bg)"/>
  <rect x="2" y="2" width="1596" height="956" rx="26" fill="none" stroke="#363646" stroke-width="2"/>

  <!-- Header -->
  <text x="84" y="92" fill="#DCD7BA" font-family="JetBrains Mono, Menlo, monospace" font-size="34" font-weight="700">RicoFlow v3 · Validation Perplexity &amp; Flow Loss</text>
  <text x="84" y="132" fill="#8B8980" font-family="JetBrains Mono, Menlo, monospace" font-size="22">8×A100-80GB · 100k steps · Optimal-Transport CFM + Spectral Contraction</text>

  <!-- Highlight Pill -->
  <rect x="1156" y="62" width="360" height="58" rx="29" fill="#233027" stroke="#98BB6C" stroke-opacity="0.65" stroke-width="2"/>
  <circle cx="1192" cy="91" r="8" fill="#98BB6C"/>
  <text x="1214" y="99" fill="#98BB6C" font-family="JetBrains Mono, Menlo, monospace" font-size="22" font-weight="700">-31.2% ppl · 1.8 ms</text>

  <!-- Plot Panel -->
  <rect x="118" y="182" width="1398" height="626" rx="18" fill="#16161D" stroke="#2A2A37" stroke-width="2"/>

  <!-- Horizontal Grid Lines & Y Ticks -->
  <g stroke="#2A2A37" stroke-width="1.5" stroke-dasharray="6,8">
    <line x1="118" y1="260" x2="1516" y2="260"/>
    <line x1="118" y1="382" x2="1516" y2="382"/>
    <line x1="118" y1="504" x2="1516" y2="504"/>
    <line x1="118" y1="626" x2="1516" y2="626"/>
    <line x1="118" y1="748" x2="1516" y2="748"/>
  </g>
  <g fill="#727169" font-family="JetBrains Mono, Menlo, monospace" font-size="20" text-anchor="end">
    <text x="102" y="267">3.2</text>
    <text x="102" y="389">2.6</text>
    <text x="102" y="511">2.0</text>
    <text x="102" y="633">1.4</text>
    <text x="102" y="755">0.8</text>
  </g>

  <!-- Vertical Grid Lines & X Ticks -->
  <g stroke="#23232F" stroke-width="1.5">
    <line x1="482" y1="182" x2="482" y2="808"/>
    <line x1="817" y1="182" x2="817" y2="808"/>
    <line x1="1152" y1="182" x2="1152" y2="808"/>
  </g>
  <g fill="#727169" font-family="JetBrains Mono, Menlo, monospace" font-size="20" text-anchor="middle">
    <text x="148" y="846">0k</text>
    <text x="482" y="846">25k</text>
    <text x="817" y="846">50k</text>
    <text x="1152" y="846">75k</text>
    <text x="1450" y="846">100k steps</text>
  </g>

  <!-- Area fills -->
  <path d="M 148 242 C 290 326, 440 398, 678 446 C 920 492, 1180 516, 1486 528 L 1486 808 L 148 808 Z" fill="url(#blueFill)"/>
  <path d="M 148 258 C 280 396, 440 538, 678 614 C 920 676, 1180 706, 1486 720 L 1486 808 L 148 808 Z" fill="url(#greenFill)"/>

  <!-- BC Transformer (Coral dashed) -->
  <path d="M 148 230 C 310 296, 470 344, 678 378 C 910 412, 1180 426, 1486 436"
        fill="none" stroke="#E46876" stroke-width="3.5" stroke-dasharray="10,8" stroke-linecap="round" opacity="0.82"/>

  <!-- DDIM-16 Baseline (Crystal Blue) -->
  <path d="M 148 242 C 290 326, 440 398, 678 446 C 920 492, 1180 516, 1486 528"
        fill="none" stroke="#7E9CD8" stroke-width="4.5" stroke-linecap="round"/>

  <!-- RicoFlow EMA (Carp Yellow subtle) -->
  <path d="M 148 274 C 280 416, 440 558, 678 634 C 920 692, 1180 718, 1486 732"
        fill="none" stroke="#E6C384" stroke-width="3" stroke-linecap="round" opacity="0.72"/>

  <!-- RicoFlow v3 (Spring Green glowing) -->
  <path d="M 148 258 C 280 396, 440 538, 678 614 C 920 676, 1180 706, 1486 720"
        fill="none" stroke="#98BB6C" stroke-width="5.5" stroke-linecap="round" filter="url(#glowGreen)"/>

  <!-- Endpoint markers & callouts -->
  <circle cx="1486" cy="528" r="7" fill="#7E9CD8" stroke="#16161D" stroke-width="3"/>
  <circle cx="1486" cy="720" r="9" fill="#98BB6C" stroke="#16161D" stroke-width="3"/>

  <!-- Delta arrow annotation -->
  <line x1="1450" y1="538" x2="1450" y2="708" stroke="#E6C384" stroke-width="2.5" stroke-dasharray="4,5"/>
  <rect x="1220" y="592" width="214" height="44" rx="10" fill="#2A2A37" stroke="#E6C384" stroke-opacity="0.55" stroke-width="1.5"/>
  <text x="1327" y="621" fill="#E6C384" font-family="JetBrains Mono, Menlo, monospace" font-size="20" font-weight="700" text-anchor="middle">Δ -31.2% ppl</text>

  <!-- Legend Bar -->
  <g transform="translate(148, 892)" font-family="JetBrains Mono, Menlo, monospace" font-size="21">
    <line x1="0" y1="0" x2="36" y2="0" stroke="#98BB6C" stroke-width="5.5" stroke-linecap="round"/>
    <text x="50" y="7" fill="#DCD7BA" font-weight="700">RicoFlow v3 (1.28)</text>

    <line x1="340" y1="0" x2="376" y2="0" stroke="#E6C384" stroke-width="3.5" stroke-linecap="round"/>
    <text x="390" y="7" fill="#C8C093">EMA Shadow</text>

    <line x1="590" y1="0" x2="626" y2="0" stroke="#7E9CD8" stroke-width="4.5" stroke-linecap="round"/>
    <text x="640" y="7" fill="#C8C093">DDIM-16 Baseline (1.94)</text>

    <line x1="1000" y1="0" x2="1036" y2="0" stroke="#E46876" stroke-width="3.5" stroke-dasharray="8,6"/>
    <text x="1050" y="7" fill="#8B8980">BC Transformer (2.62)</text>
  </g>
</svg>
EOF

rsvg-convert -w 1600 -h 960 "$FIXTURE_DIR/figures/loss.svg" -o "$FIXTURE_DIR/figures/loss.png"

# ----------------------------------------------------------------------------
# 3. Crisp 3x3 Rollout Video Contact Sheet PNG (1440x864) for demos/rollout.mp4
# ----------------------------------------------------------------------------
python3 - "$FIXTURE_DIR/demos/rollout-sheet.svg" <<'PY'
import sys, math
out = sys.argv[1]
W, H = 1440, 864
pad = 22
header_h = 56
cols, rows = 3, 3
cw = (W - pad * (cols + 1)) / cols
ch = (H - header_h - pad * (rows + 1)) / rows

parts = [f'''<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" viewBox="0 0 {W} {H}">
<rect width="{W}" height="{H}" rx="20" fill="#16161D"/>
<rect x="1.5" y="1.5" width="{W-3}" height="{H-3}" rx="18.5" fill="none" stroke="#363646" stroke-width="2"/>
<text x="{pad+4}" y="38" fill="#DCD7BA" font-family="JetBrains Mono, Menlo, monospace" font-size="20" font-weight="700">demos/rollout.mp4 · 3×3 Contact Sheet</text>
<text x="{W-pad-4}" y="38" fill="#7AA89F" font-family="JetBrains Mono, Menlo, monospace" font-size="18" text-anchor="end">Split-S Track · 500 Hz RicoFlow · 00:06.0 H.264</text>
''']

# 9 progressive frames along an agile figure-8 trajectory through glowing gates
for idx in range(9):
    r, c = divmod(idx, 3)
    x0 = pad + c * (cw + pad)
    y0 = header_h + pad + r * (ch + pad)
    t = idx / 8.0
    ts = f"00:0{t*5.6:.1f}"
    vel = 9.4 + 4.8 * math.sin(t * math.pi)
    err = 2.1 + 1.1 * abs(math.cos(t * 2.3))

    # Perspective grid + glowing figure-8 path + moving drone dot
    pts = []
    for k in range(32):
        u = k / 31.0
        px = x0 + cw * (0.14 + 0.72 * u)
        py = y0 + ch * (0.56 - 0.24 * math.sin(u * math.pi * 2.0 + 0.4))
        pts.append((px, py))
    active_n = max(3, int(3 + t * 28))
    trail = " ".join(f"{px:.1f},{py:.1f}" for px, py in pts[:active_n])
    full_path = " ".join(f"{px:.1f},{py:.1f}" for px, py in pts)
    dx, dy = pts[active_n - 1]

    # Gate markers
    g1x, g1y = pts[9]
    g2x, g2y = pts[22]

    parts.append(f'''
  <g>
    <rect x="{x0:.1f}" y="{y0:.1f}" width="{cw:.1f}" height="{ch:.1f}" rx="12" fill="#1F1F28" stroke="#363646" stroke-width="1.5"/>
    <line x1="{x0+14:.1f}" y1="{y0+ch*0.76:.1f}" x2="{x0+cw-14:.1f}" y2="{y0+ch*0.76:.1f}" stroke="#2A2A37" stroke-width="1.2"/>
    <line x1="{x0+14:.1f}" y1="{y0+ch*0.52:.1f}" x2="{x0+cw-14:.1f}" y2="{y0+ch*0.52:.1f}" stroke="#262632" stroke-width="1"/>
    <polyline points="{full_path}" fill="none" stroke="#363646" stroke-width="2.5" stroke-dasharray="5,5"/>
    <rect x="{g1x-10:.1f}" y="{g1y-24:.1f}" width="20" height="48" rx="4" fill="none" stroke="#E6C384" stroke-width="2.2" opacity="0.85"/>
    <rect x="{g2x-10:.1f}" y="{g2y-24:.1f}" width="20" height="48" rx="4" fill="none" stroke="#957FB8" stroke-width="2.2" opacity="0.85"/>
    <polyline points="{trail}" fill="none" stroke="#7AA89F" stroke-width="4" stroke-linecap="round" stroke-linejoin="round"/>
    <circle cx="{dx:.1f}" cy="{dy:.1f}" r="11" fill="#98BB6C" opacity="0.28"/>
    <circle cx="{dx:.1f}" cy="{dy:.1f}" r="5.5" fill="#98BB6C" stroke="#DCD7BA" stroke-width="1.8"/>
    <rect x="{x0+10:.1f}" y="{y0+10:.1f}" width="84" height="24" rx="6" fill="#16161D" fill-opacity="0.9"/>
    <text x="{x0+18:.1f}" y="{y0+26.5:.1f}" fill="#E6C384" font-family="JetBrains Mono, Menlo, monospace" font-size="13" font-weight="700">{ts}</text>
    <text x="{x0+cw-12:.1f}" y="{y0+26:.1f}" fill="#938AA9" font-family="JetBrains Mono, Menlo, monospace" font-size="12" text-anchor="end">#{idx+1}</text>
    <text x="{x0+14:.1f}" y="{y0+ch-12:.1f}" fill="#98BB6C" font-family="JetBrains Mono, Menlo, monospace" font-size="12.5">v={vel:.1f} m/s</text>
    <text x="{x0+cw-14:.1f}" y="{y0+ch-12:.1f}" fill="#8B8980" font-family="JetBrains Mono, Menlo, monospace" font-size="12.5" text-anchor="end">e={err:.1f} cm</text>
  </g>''')

parts.append("</svg>")
with open(out, "w") as f:
    f.write("".join(parts))
PY

rsvg-convert -w 1440 -h 864 "$FIXTURE_DIR/demos/rollout-sheet.svg" -o "$FIXTURE_DIR/demos/rollout-sheet.png"

echo "[fixtures] Done:"
ls -lh "$FIXTURE_DIR/paper.pdf" "$FIXTURE_DIR"/paper-page-*.png "$FIXTURE_DIR/figures/loss.png" "$FIXTURE_DIR/demos/rollout-sheet.png"

<?php
namespace App;

function main(): void {
    $g = new Greeter();
    echo $g->greet("x");
    $g->nope();
    undefined_fn();
}
